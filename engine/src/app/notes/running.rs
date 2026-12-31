//! How a note is made, from the key to the finished text, and how that is stopped.
//!
//! A translation needs only a program: it gets the text and writes another one. For a transcript
//! the worker first fetches the sound ([`MatrixCmd::FetchSpeech`]). If the program needs it
//! converted, the shell makes an empty file for that ([`App::take_wav_requests`]). Then the program
//! is started, which is again up to the shell ([`App::take_note_starts`]), and its last word
//! becomes the note ([`App::on_note_done`]). Whatever comes for a run that was stopped meanwhile is
//! dropped.

use tokio::sync::oneshot;

use super::{Phase, Run, WavRequest};
use crate::app::App;
use crate::app::worker_restart::STOPPED;
use crate::audio::TempAudio;
use crate::images::human_size_up;
use crate::matrix::MatrixCmd;
use crate::model::Message;
use crate::notes::{self, NoteKind, NoteState, Transcriber};
use crate::palette::NoteOffer;
use crate::textcmd;

impl App {
    /// The key, the menu and the palette: transcribes or translates the selected
    /// message, or stops, hides or shows what is there (see the top of `app/notes.rs`).
    pub(in crate::app) fn toggle_note(&mut self, kind: NoteKind) {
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
    pub(in crate::app) fn redo_note(&mut self, kind: NoteKind) {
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
    pub(in crate::app) fn click_note(&mut self, index: usize, kind: NoteKind) {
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
                    self.show_toast(self.offline_or_demo_notice());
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

    pub(in crate::app) fn on_speech_fetched(&mut self, id: u64, result: Result<TempAudio, String>) {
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

    /// Programs for the event loop to start.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn take_note_starts(&mut self) -> Vec<textcmd::Request> {
        std::mem::take(&mut self.notes.starts)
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

    /// Stops what runs for this note; the note goes.
    pub(super) fn stop_note(&mut self, event: &str, kind: NoteKind) {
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
    pub(in crate::app) fn stop_selected_note(&mut self) -> bool {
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
    pub(in crate::app) fn no_speech_comes(&mut self) {
        let runs = self.notes.runs.iter();
        let fetching = runs.filter(|run| matches!(run.phase, Phase::Fetching));
        for id in fetching.map(|run| run.id).collect::<Vec<_>>() {
            self.on_speech_fetched(id, Err(STOPPED.to_owned()));
        }
    }
}

#[cfg(test)]
mod tests;
