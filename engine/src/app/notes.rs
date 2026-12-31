//! Transcripts and translations on `App` (see `crate::notes`): the two actions, what the
//! worker (the sound's file) and the programs (their text) answer, and the settings.
//!
//! Both act on the selected message and only when asked: the key, the button on the
//! message, the message's menu or the palette. The same again on a message whose
//! program runs stops it, on a finished note hides it, and on a hidden one shows it
//! (nothing is run again). `Esc` in the messages stops what runs for the selected
//! message. One program runs per message, and [`notes::MAX_RUNNING`] at once.
//!
//! A note stays with its message while the app runs, whatever room is open; with
//! `keep_notes` on, the finished ones are also written to a file in the profile's data
//! folder and read again at the next start.

use std::fmt;
use std::path::PathBuf;

use tokio::sync::oneshot;

use super::App;
use super::worker_restart::STOPPED;
use crate::audio::TempAudio;
use crate::images::human_size_up;
use crate::matrix::MatrixCmd;
use crate::modal::TextSetting;
use crate::model::{Message, MsgKind, SendState};
use crate::notes::{
    self, NoTranscriber, NoTranslator, NoteKind, NoteState, Notes, Transcriber, Translator,
};
use crate::palette::{NoteCaps, NoteOffer};
use crate::storage::{Key, Removal, Storage};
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

    /// What the settings show for the transcribe command.
    pub fn transcribe_text(&self) -> String {
        let auto = crate::audio::is_auto(&self.transcribe_command);
        match (&self.transcriber, auto) {
            (
                Ok(Transcriber::Whisper {
                    ffmpeg: Some(_), ..
                }),
                _,
            ) => "auto: whisper-cli, with ffmpeg".to_owned(),
            (Ok(Transcriber::Whisper { ffmpeg: None, .. }), _) => "auto: whisper-cli".to_owned(),
            (Err(why), true) => format!("auto: {}", why.message()),
            (Ok(_), _) => crate::text::sanitize_line(self.transcribe_command.trim()),
            (Err(_), false) => format!(
                "{} (not found)",
                crate::text::sanitize_line(self.transcribe_command.trim())
            ),
        }
    }

    /// What the settings show for the translate command.
    pub fn translate_text(&self) -> String {
        let command = crate::text::sanitize_line(self.translate_command.trim());
        match &self.translator {
            Ok(_) => command,
            Err(NoTranslator::NotSet) => "(not set)".to_owned(),
            Err(_) => format!("{command} (not found)"),
        }
    }

    fn run_for(&self, event: &str) -> Option<&Run> {
        self.runs.iter().find(|run| run.event == event)
    }

    fn save(&self, storage: &dyn Storage) -> anyhow::Result<()> {
        match (self.stored, &self.owner, self.keep) {
            (true, Some(owner), true) => self.notes.save(storage, owner),
            _ => Ok(()),
        }
    }
}

/// The text of `message` that can be translated: what it says now (an edit's new
/// text), or the caption of a picture or file. `None` for a deleted message, one that
/// could not be decrypted, and anything without text of its own.
fn own_text(message: &Message) -> Option<String> {
    if !matches!(
        message.kind,
        MsgKind::Text | MsgKind::Emote | MsgKind::Notice
    ) || message.poll.is_some()
    {
        return None;
    }
    let text = if let Some(file) = &message.file {
        // As `matrix::convert` writes it: the file's line, its waveform's where it
        // has one, then the caption.
        let bars = file
            .audio
            .as_ref()
            .map(|meta| crate::audio::bars(&meta.waveform))
            .filter(|bars| !bars.is_empty());
        let mut lines = message.body.lines().skip(1).peekable();
        if bars.is_some() && lines.peek().copied() == bars.as_deref() {
            lines.next();
        }
        lines.collect::<Vec<_>>().join("\n")
    } else if let Some(image) = &message.image {
        image.caption.clone().unwrap_or_default()
    } else {
        message.body.clone()
    };
    (!crate::text::is_blank(&text)).then_some(text)
}

impl App {
    /// Where the copies of sounds go, and that notes are kept in the storage across
    /// restarts. Notes are read only once `LoggedIn` names the account (see
    /// [`Self::load_notes`]); what was kept while `keep_notes` was on is removed if
    /// the setting is off.
    pub fn keep_notes_stored(&mut self, dir: PathBuf) {
        self.notes.dir = Some(dir);
        if !self.notes.keep {
            let _ = self.storage.remove(&Key::Notes, Removal::Value);
        }
        self.notes.stored = true;
    }

    /// For tests: notes are kept in the file `file`, the copies of sounds go to `dir`.
    #[cfg(test)]
    pub(super) fn set_note_paths(&mut self, dir: PathBuf, file: PathBuf) {
        let files = self.storage.files().expect("the app's storage is files");
        *files = std::mem::take(files).with_notes(file);
        self.keep_notes_stored(dir);
    }

    /// Reads the kept notes for `owner` once the session is up. A file with no owner,
    /// or another account's, is discarded.
    pub(super) fn load_notes(&mut self, owner: &str) {
        self.notes.notes.clear();
        self.notes.owner = Some(owner.to_owned());
        if self.notes.stored {
            if self.notes.keep {
                if let Some(problem) = self.notes.notes.load(self.storage.as_ref(), owner) {
                    tracing::warn!("the file of kept notes could not be taken in");
                    self.show_toast(problem);
                }
            } else {
                let _ = self.storage.remove(&Key::Notes, Removal::Value);
            }
        }
    }

    /// Programs for the event loop to start.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn take_note_starts(&mut self) -> Vec<textcmd::Request> {
        std::mem::take(&mut self.notes.starts)
    }

    /// For the doctor: what the settings come to, without the commands themselves.
    pub(super) fn notes_found(&self) -> (notes::TranscribeFound, notes::TranslateFound) {
        (
            notes::TranscribeFound::of(&self.notes.transcriber),
            notes::TranslateFound::of(&self.notes.translator),
        )
    }

    /// The notes, for drawing.
    pub(crate) fn notes(&self) -> &Notes {
        &self.notes.notes
    }

    /// The text a translation of `message` would be made from: its own, or, for a
    /// voice or audio message without a caption, its transcript.
    fn translatable(&self, message: &Message) -> Option<String> {
        own_text(message).or_else(|| {
            let event = message.event_id().filter(|_| message.is_sound())?;
            match &self.notes.notes.get(event, NoteKind::Transcript)?.state {
                NoteState::Done(text) => Some(text.clone()),
                NoteState::Running | NoteState::Failed(_) => None,
            }
        })
    }

    /// What a note of `kind` under `message` is made from (see `notes::source`): the
    /// sound, or the text and the language. `None`: there is nothing to make one from.
    fn note_source(&self, message: &Message, kind: NoteKind) -> Option<u64> {
        match kind {
            NoteKind::Transcript => message
                .file
                .as_ref()
                .filter(|_| message.is_sound())
                .map(|file| notes::source(&[&file.key])),
            NoteKind::Translation => {
                let text = self.translatable(message)?;
                let language = notes::language(&self.notes.translate_language);
                Some(notes::source(&[&text, &language]))
            }
        }
    }

    /// Whether `note` is what its message says now: not the translation of a text
    /// that was edited since or into another language than the one set, and nothing
    /// under a deleted message. A stale note is as good as none: it is not drawn, and
    /// the action makes it anew.
    pub(crate) fn note_current(
        &self,
        message: &Message,
        kind: NoteKind,
        note: &notes::Note,
    ) -> bool {
        if message.kind == MsgKind::Redacted {
            return false;
        }
        match note.state {
            NoteState::Running => true,
            NoteState::Done(_) | NoteState::Failed(_) => self
                .note_source(message, kind)
                .is_some_and(|source| note.is_of(source)),
        }
    }

    /// What the action of `kind` would do with `message` now.
    pub(crate) fn note_offer(&self, message: &Message, kind: NoteKind) -> NoteOffer {
        let action = match kind {
            NoteKind::Transcript => crate::action::Action::Transcribe,
            NoteKind::Translation => crate::action::Action::Translate,
        };
        if !action.available_on(self.platform) {
            return NoteOffer::NotThis;
        }
        let Some(event) = message.event_id() else {
            return NoteOffer::NotThis;
        };
        if message.state != SendState::Sent {
            return NoteOffer::NotThis;
        }
        let note = self
            .notes
            .notes
            .get(event, kind)
            .filter(|note| self.note_current(message, kind, note));
        match note.map(|note| (&note.state, note.hidden)) {
            Some((NoteState::Running, _)) => NoteOffer::Stop,
            Some((NoteState::Done(_), true)) => NoteOffer::Show,
            Some((NoteState::Done(_), false)) => NoteOffer::Hide,
            Some((NoteState::Failed(_), _)) | None => self.note_run(message, kind),
        }
    }

    /// Whether a note of `kind` could be made for `message` now: `Run`, or why not.
    fn note_run(&self, message: &Message, kind: NoteKind) -> NoteOffer {
        if message.kind == MsgKind::Redacted {
            return NoteOffer::NotThis;
        }
        match kind {
            NoteKind::Transcript if !message.is_sound() => NoteOffer::NotThis,
            NoteKind::Transcript => match &self.notes.transcriber {
                Ok(_) if !self.is_demo() => NoteOffer::Run,
                Ok(_) => NoteOffer::NotThis,
                Err(why) => NoteOffer::Unavailable(why.message()),
            },
            NoteKind::Translation if self.translatable(message).is_none() => NoteOffer::NotThis,
            NoteKind::Translation => match &self.notes.translator {
                Ok(_) => NoteOffer::Run,
                Err(why) => NoteOffer::Unavailable(why.message()),
            },
        }
    }

    /// What the two actions would do with the selected message, for the palette, the
    /// menu and the hints. With no message for it selected: why it is not set up, if
    /// it is not.
    pub(crate) fn note_caps(&self) -> NoteCaps {
        self.note_caps_for(self.timeline.selected)
    }

    /// Same as [`Self::note_caps`] for a specific message selection (used by the command
    /// palette so it obeys the same selection eligibility as message actions).
    pub(crate) fn note_caps_for(&self, index: Option<usize>) -> NoteCaps {
        let selected = index.and_then(|index| self.messages().get(index));
        let offer = |kind: NoteKind, why: Option<&'static str>| match selected
            .map(|message| self.note_offer(message, kind))
        {
            Some(NoteOffer::NotThis) | None => {
                why.map_or(NoteOffer::NotThis, NoteOffer::Unavailable)
            }
            Some(offer) => offer,
        };
        // A finished note can be made anew where one could be made at all.
        let again = |kind: NoteKind, why: Option<&'static str>| {
            let finished = selected.filter(|message| {
                matches!(
                    self.note_offer(message, kind),
                    NoteOffer::Hide | NoteOffer::Show
                )
            });
            match finished.map(|message| self.note_run(message, kind)) {
                Some(NoteOffer::Run) => NoteOffer::Run,
                _ => why.map_or(NoteOffer::NotThis, NoteOffer::Unavailable),
            }
        };
        let transcriber = self.notes.transcriber.as_ref();
        let no_transcriber = transcriber.err().map(|why| why.message());
        let translator = self.notes.translator.as_ref();
        let no_translator = translator.err().map(|why| why.message());
        NoteCaps {
            transcribe: offer(NoteKind::Transcript, no_transcriber),
            translate: offer(NoteKind::Translation, no_translator),
            transcribe_again: again(NoteKind::Transcript, no_transcriber),
            translate_again: again(NoteKind::Translation, no_translator),
        }
    }

    /// The key, the menu and the palette: transcribes or translates the selected
    /// message, or stops, hides or shows what is there (see the top of this file).
    pub(super) fn toggle_note(&mut self, kind: NoteKind) {
        let Some(message) = self
            .timeline
            .selected
            .and_then(|index| self.messages().get(index))
            .cloned()
        else {
            self.show_toast(match kind {
                NoteKind::Transcript => "Select a voice or audio message to transcribe it",
                NoteKind::Translation => "Select a message to translate it",
            });
            return;
        };
        let event = message.event_id().map(str::to_owned);
        match (self.note_offer(&message, kind), event) {
            (NoteOffer::Stop, Some(event)) => self.stop_note(&event, kind),
            (NoteOffer::Hide | NoteOffer::Show, Some(event)) => {
                self.notes.notes.toggle_hidden(&event, kind);
                self.note_kept();
            }
            (NoteOffer::Run, Some(event)) => self.start_note(event, &message, kind),
            (NoteOffer::Unavailable(why), _) => {
                let what = match kind {
                    NoteKind::Transcript => "Transcribing",
                    NoteKind::Translation => "Translating",
                };
                self.show_toast(format!("{what} is not set up: {why}"));
            }
            _ => self.show_toast(match kind {
                NoteKind::Transcript if message.is_sound() => {
                    "The demo has no account to fetch the audio with"
                }
                NoteKind::Transcript => "Only voice and audio messages can be transcribed",
                NoteKind::Translation => "This message has no text to translate",
            }),
        }
        self.dirty = true;
    }

    /// "Transcribe again" and "Translate again": the finished note under the selected
    /// message is made anew and replaced.
    pub(super) fn redo_note(&mut self, kind: NoteKind) {
        let message = self
            .timeline
            .selected
            .and_then(|index| self.messages().get(index))
            .cloned();
        let event = message
            .as_ref()
            .and_then(Message::event_id)
            .map(str::to_owned);
        let (Some(message), Some(event)) = (message, event) else {
            return;
        };
        let finished = matches!(
            self.note_offer(&message, kind),
            NoteOffer::Hide | NoteOffer::Show
        );
        if finished && self.note_run(&message, kind) == NoteOffer::Run {
            self.start_note(event, &message, kind);
        } else {
            self.show_toast(match kind {
                NoteKind::Transcript => "There is no transcript here that could be made again",
                NoteKind::Translation => "There is no translation here that could be made again",
            });
        }
        self.dirty = true;
    }

    /// A click on a message's button: as the key on that message.
    pub(super) fn click_note(&mut self, index: usize, kind: NoteKind) {
        self.cancel_pending_jump();
        self.set_focus(crate::action::Pane::Timeline);
        if !self.selectable(index) {
            return;
        }
        self.timeline.selected = Some(index);
        self.perform(match kind {
            NoteKind::Transcript => crate::action::Action::Transcribe,
            NoteKind::Translation => crate::action::Action::Translate,
        });
    }

    fn start_note(&mut self, event: String, message: &Message, kind: NoteKind) {
        if self.notes.run_for(&event).is_some() {
            self.show_toast("A program already runs for this message: wait, or stop it");
            return;
        }
        if self.notes.runs.len() >= notes::MAX_RUNNING {
            self.show_toast(format!(
                "{} programs run already: wait for one, or stop it",
                notes::MAX_RUNNING
            ));
            return;
        }
        self.notes.next_id += 1;
        let id = self.notes.next_id;
        let source = self.note_source(message, kind).unwrap_or(0);
        let (phase, one_paragraph) = match kind {
            NoteKind::Transcript => {
                let (Some(file), Some(dir)) = (message.file.clone(), self.notes.dir.clone()) else {
                    self.show_toast("Audio cannot be transcribed here");
                    return;
                };
                // The player's limit: a larger file is not fetched into memory.
                if let Some(size) = file.size.filter(|size| *size > crate::audio::MAX_FILE) {
                    self.show_toast(format!(
                        "{} is {}, too large to transcribe here",
                        file.name,
                        // Rounded up: over the limit, never read as it.
                        human_size_up(size)
                    ));
                    return;
                }
                if !self.is_demo() && !self.worker_live() {
                    self.show_toast(self.offline_or_demo_reason());
                    return;
                }
                let one = self
                    .notes
                    .transcriber
                    .as_ref()
                    .is_ok_and(Transcriber::one_paragraph);
                self.send_matrix(MatrixCmd::FetchSpeech { id, file, dir });
                (Phase::Fetching, one)
            }
            NoteKind::Translation => {
                let (Some(text), Ok(translator)) =
                    (self.translatable(message), self.notes.translator.clone())
                else {
                    return;
                };
                let language = notes::language(&self.notes.translate_language);
                let (stop, cancel) = oneshot::channel();
                self.notes.starts.push(textcmd::Request {
                    id,
                    steps: vec![translator.step(&text, &language)],
                    files: Vec::new(),
                    cancel,
                });
                (Phase::Running(stop), false)
            }
        };
        self.notes.runs.push(Run {
            id,
            event: event.clone(),
            kind,
            phase,
            one_paragraph,
        });
        self.notes
            .notes
            .set_from(&event, kind, NoteState::Running, source);
    }

    /// Stops what runs for this note; the note goes.
    fn stop_note(&mut self, event: &str, kind: NoteKind) {
        let Some(at) = self
            .notes
            .runs
            .iter()
            .position(|run| run.event == event && run.kind == kind)
        else {
            return;
        };
        let run = self.notes.runs.remove(at);
        // A program not started yet goes with its request (and its files).
        self.notes.starts.retain(|request| request.id != run.id);
        self.notes.wavs.retain(|request| request.id != run.id);
        match run.phase {
            Phase::Fetching => self.send_matrix(MatrixCmd::CancelSpeech { id: run.id }),
            // The fetched sound's file goes with it.
            Phase::Converting { .. } => {}
            // The program's task kills it (also if it has gone already).
            Phase::Running(stop) => {
                let _ = stop.send(());
            }
        }
        self.notes.notes.remove(event, kind);
        self.dirty = true;
    }

    /// `Esc` in the messages: stops what runs for the selected message. False if
    /// nothing does.
    pub(super) fn stop_selected_note(&mut self) -> bool {
        let running = self
            .timeline
            .selected
            .and_then(|index| self.messages().get(index))
            .and_then(Message::event_id)
            .and_then(|event| self.notes.run_for(event))
            .map(|run| (run.event.clone(), run.kind));
        match running {
            Some((event, kind)) => {
                self.stop_note(&event, kind);
                true
            }
            None => false,
        }
    }

    /// The session goes (soft logout, logout, or reset): nothing of its messages stays
    /// in memory. What runs is stopped (a sound still on its way from the worker would
    /// never come), the in-memory notes are forgotten, and the owner is cleared. The
    /// file on disk stays across a soft logout (`NeedReauth`) and is removed separately
    /// on `NeedLogin` ([`Self::remove_notes_file`]) or a logout ([`Self::remove_all_notes`]).
    pub(super) fn forget_notes(&mut self) {
        self.stop_notes();
        let NotesState {
            notes,
            owner,
            // Ended with what ran, just now.
            runs: _,
            starts: _,
            wavs: _,
            // The settings, and what they come to on this system.
            transcribe_command: _,
            transcribe_model: _,
            transcriber: _,
            translate_command: _,
            translator: _,
            translate_language: _,
            keep: _,
            stored: _,
            dir: _,
            // Counts on.
            next_id: _,
        } = &mut self.notes;
        notes.clear();
        *owner = None;
    }

    /// Deletes the kept-notes file on disk (when the profile has no session: a login is
    /// needed).
    pub(super) fn remove_notes_file(&mut self) {
        if self.notes.stored
            && let Err(err) = self.storage.remove(&Key::Notes, Removal::Value)
        {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not remove the notes");
        }
    }

    /// Removes the kept notes with whatever was left half written for them: for a
    /// logout (see `forget_what_the_account_kept`).
    pub(super) fn remove_all_notes(&mut self) {
        if self.notes.stored
            && let Err(err) = self.storage.remove(&Key::Notes, Removal::All)
        {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not remove the notes");
        }
    }

    /// A deleted message loses its notes, here and in the file of kept ones: what it
    /// said is to be gone. Called when the open room's messages change.
    pub(super) fn forget_notes_of_deleted(&mut self) {
        if self.notes.notes.is_empty() {
            return;
        }
        let gone: Vec<String> = self
            .messages()
            .iter()
            .filter(|message| message.kind == MsgKind::Redacted)
            .filter_map(Message::event_id)
            .filter(|event| self.notes.notes.of(event).next().is_some())
            .map(str::to_owned)
            .collect();
        if gone.is_empty() {
            return;
        }
        for event in &gone {
            for kind in NoteKind::ALL {
                self.stop_note(event, kind);
                self.notes.notes.remove(event, kind);
            }
        }
        self.note_kept();
    }

    /// Stops every program: each is told to end (or its download given up) and its
    /// "…ing" note goes. Finished notes stay. The app ends, or the account goes.
    pub(crate) fn stop_notes(&mut self) {
        let running: Vec<(String, NoteKind)> = self
            .notes
            .runs
            .iter()
            .map(|run| (run.event.clone(), run.kind))
            .collect();
        for (event, kind) in running {
            self.stop_note(&event, kind);
        }
    }

    /// The worker has stopped: the sounds that it was fetching do not come any more.
    pub(super) fn no_speech_comes(&mut self) {
        let runs = self.notes.runs.iter();
        let fetching = runs.filter(|run| matches!(run.phase, Phase::Fetching));
        for id in fetching.map(|run| run.id).collect::<Vec<_>>() {
            self.on_speech_fetched(id, Err(STOPPED.to_owned()));
        }
    }

    pub(super) fn on_speech_fetched(&mut self, id: u64, result: Result<TempAudio, String>) {
        let Some(at) = self
            .notes
            .runs
            .iter()
            .position(|run| run.id == id && matches!(run.phase, Phase::Fetching))
        else {
            // Given up meanwhile: the file goes with the answer.
            return;
        };
        self.dirty = true;
        let ready = result.and_then(|sound| {
            let transcriber = self
                .notes
                .transcriber
                .clone()
                .map_err(|why| why.message().to_owned())?;
            Ok((sound, transcriber))
        });
        let (sound, transcriber) = match ready {
            Ok(ready) => ready,
            Err(why) => return self.fail_run(at, why),
        };
        // The converted sound lies next to the fetched one, under the same kind of
        // name, and goes with it; its file is the shell's to make.
        match (&self.notes.dir, transcriber.converts()) {
            (Some(dir), true) => {
                self.notes.wavs.push(WavRequest {
                    id,
                    dir: dir.clone(),
                });
                self.notes.runs[at].phase = Phase::Converting { sound, transcriber };
            }
            _ => self.start_transcription(at, sound, &transcriber, None),
        }
    }

    /// The files for converted sounds the shell is to make, each answered with
    /// [`Self::on_wav_file`].
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn take_wav_requests(&mut self) -> Vec<WavRequest> {
        std::mem::take(&mut self.notes.wavs)
    }

    /// The shell made the file for a converted sound, or could not: the program starts,
    /// or the note says why not.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn on_wav_file(&mut self, request: WavRequest, wav: std::io::Result<TempAudio>) {
        let Some(at) = self.notes.runs.iter().position(|run| run.id == request.id) else {
            // Given up meanwhile: the file goes with the answer.
            return;
        };
        let phase = std::mem::replace(&mut self.notes.runs[at].phase, Phase::Fetching);
        let Phase::Converting { sound, transcriber } = phase else {
            self.notes.runs[at].phase = phase;
            return;
        };
        self.dirty = true;
        match wav {
            Ok(wav) => self.start_transcription(at, sound, &transcriber, Some(wav)),
            Err(_) => self.fail_run(at, "it could not be put into a file".to_owned()),
        }
    }

    /// The program of run `at` is to start on the fetched sound (and `wav`, the file
    /// for the converted sound, when the transcriber converts it).
    fn start_transcription(
        &mut self,
        at: usize,
        sound: TempAudio,
        transcriber: &Transcriber,
        wav: Option<TempAudio>,
    ) {
        let steps = transcriber.steps(sound.path(), wav.as_ref().map(TempAudio::path));
        let (stop, cancel) = oneshot::channel();
        self.notes.starts.push(textcmd::Request {
            id: self.notes.runs[at].id,
            steps,
            files: std::iter::once(sound).chain(wav).collect(),
            cancel,
        });
        self.notes.runs[at].phase = Phase::Running(stop);
    }

    /// Run `at` ends before its program started: the note says why.
    fn fail_run(&mut self, at: usize, why: String) {
        let run = self.notes.runs.remove(at);
        self.notes
            .notes
            .set(&run.event, run.kind, NoteState::Failed(why));
    }

    /// A program's last word: its text becomes the note.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn on_note_done(&mut self, done: textcmd::Done) {
        let Some(at) = self.notes.runs.iter().position(|run| run.id == done.id) else {
            // Stopped meanwhile.
            return;
        };
        let run = self.notes.runs.remove(at);
        self.dirty = true;
        let state = match done.result {
            Ok(output) => {
                let text = notes::clean(&output.text, run.one_paragraph);
                if text.is_empty() {
                    NoteState::Failed("the program wrote no text".to_owned())
                } else {
                    NoteState::Done(text)
                }
            }
            Err(failure) => match notes::failure_text(failure) {
                Some(why) => NoteState::Failed(why),
                None => {
                    self.notes.notes.remove(&run.event, run.kind);
                    return;
                }
            },
        };
        self.notes.notes.set(&run.event, run.kind, state);
        self.note_kept();
    }

    /// The file of kept notes follows a change, where they are kept.
    fn note_kept(&mut self) {
        if let Err(err) = self.notes.save(self.storage.as_ref()) {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not keep the notes");
            self.show_toast("The notes could not be written to their file");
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

    /// Enter on one of the text rows of the settings: kept, and looked up at once.
    pub(super) fn set_transcribe_command(&mut self, text: &str) {
        let setting = if crate::audio::is_auto(text) {
            "auto".to_owned()
        } else {
            text.trim().to_owned()
        };
        self.notes.transcribe_command = setting.clone();
        self.save_setting("transcribe_command", setting);
        self.look_up_transcriber();
    }

    pub(super) fn set_transcribe_model(&mut self, text: &str) {
        let setting = text.trim().to_owned();
        self.notes.transcribe_model = setting.clone();
        self.save_setting("transcribe_model", setting);
        self.look_up_transcriber();
    }

    fn look_up_transcriber(&mut self) {
        self.notes.transcriber = self
            .probes
            .transcriber(&self.notes.transcribe_command, &self.notes.transcribe_model);
        let said = match &self.notes.transcriber {
            Ok(Transcriber::Whisper {
                ffmpeg: Some(_), ..
            }) => "Voice and audio are transcribed with whisper-cli (and ffmpeg)".to_owned(),
            Ok(Transcriber::Whisper { ffmpeg: None, .. }) => {
                "Voice and audio are transcribed with whisper-cli".to_owned()
            }
            Ok(Transcriber::Own { .. }) => {
                "Voice and audio are transcribed with your command".to_owned()
            }
            Err(why) => format!("Transcribing is not offered: {}", why.message()),
        };
        self.show_toast(said);
    }

    pub(super) fn set_translate_command(&mut self, text: &str) {
        let setting = text.trim().to_owned();
        self.notes.translator = self.probes.translator(&setting);
        self.notes.translate_command = setting.clone();
        self.save_setting("translate_command", setting);
        let said = match &self.notes.translator {
            Ok(_) => format!(
                "Messages are translated into {} with your command",
                notes::language(&self.notes.translate_language)
            ),
            Err(why) => format!("Translating is not offered: {}", why.message()),
        };
        self.show_toast(said);
    }

    pub(super) fn set_translate_language(&mut self, text: &str) {
        let setting = notes::language(text);
        if text.trim().starts_with('-') {
            self.show_toast("A language cannot start with \"-\": it would read as an option");
        }
        // Translations into the language before are not shown as the current ones.
        self.notes.notes.rev += 1;
        self.notes.translate_language = setting.clone();
        self.save_setting("translate_language", setting);
    }

    /// The `keep_notes` switch: on writes what there is, off removes the file.
    pub(super) fn toggle_keep_notes(&mut self) {
        self.notes.keep = !self.notes.keep;
        self.save_setting("keep_notes", self.notes.keep);
        let done = match (self.notes.stored, self.notes.keep) {
            (true, true) => self.notes.save(self.storage.as_ref()),
            (true, false) => {
                let removed = self.storage.remove(&Key::Notes, Removal::Value);
                if removed.is_ok() {
                    self.notes.notes.file_is_gone();
                }
                removed
            }
            (false, _) => Ok(()),
        };
        if let Err(err) = done {
            tracing::warn!(why = %crate::logsafe::kind_any(&err), "could not write or remove the notes");
            self.show_toast("The file of notes could not be written or removed");
        }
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
