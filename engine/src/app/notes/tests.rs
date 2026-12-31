//! The tests of `app/notes.rs`: transcripts and translations of messages.

use std::sync::Arc;

use matrix_sdk::ruma::events::room::MediaSource;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::{Action, Pane};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::matrix::{MatrixEvent, MatrixHandle, SyncStatus};
use crate::model::{Attachment, AudioMeta, ItemRef, MediaKind, Room, RoomKind};
use crate::textcmd::tests::Dir;
use crate::textcmd::{Done, Failure, Output};
use crate::ui::hit::HitId;

fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn voice(id: &str) -> Message {
    let address = format!("mxc://example.org/{id}");
    Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "alice".to_owned(),
        time: "10:00".to_owned(),
        day: "Today".to_owned(),
        body: format!("🎤 {id}.ogg · 0:12 · 2.0 kB"),
        file: Some(Attachment {
            key: address.clone(),
            name: format!("{id}.ogg"),
            size: Some(2000),
            kind: MediaKind::Voice,
            source: Box::new(MediaSource::Plain(address.as_str().into())),
            audio: Some(Arc::new(AudioMeta {
                duration: Some(std::time::Duration::from_secs(12)),
                waveform: Vec::new(),
                mime: Some("audio/ogg".to_owned()),
            })),
            mime: None,
            gif_loop: false,
        }),
        ..Message::default()
    }
}

fn text(id: &str, body: &str) -> Message {
    Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "bob".to_owned(),
        time: "10:01".to_owned(),
        day: "Today".to_owned(),
        body: body.to_owned(),
        ..Message::default()
    }
}

/// An app with an account (a fake worker) and a room showing `messages`; programs
/// are "found" but never started: the tests take their requests.
fn app_with(
    messages: Vec<Message>,
    dir: &Dir,
    ffmpeg: bool,
) -> (App, UnboundedReceiver<MatrixCmd>) {
    let (mut app, commands) = bare_app(messages);
    app.set_test_notes(dir.0.as_path().to_owned(), ffmpeg);
    (app, commands)
}

/// The same with nothing set up.
fn bare_app(messages: Vec<Message>) -> (App, UnboundedReceiver<MatrixCmd>) {
    let mut app = App::demo();
    let (handle, commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.sync = Some(SyncStatus::Synced);
    let mut alpha = Room::new("!alpha", "Alpha", RoomKind::Room);
    alpha.messages = messages;
    app.rooms = vec![alpha, Room::new("!beta", "Beta", RoomKind::Room)];
    app.active = 0;
    app.focus = Pane::Timeline;
    app.timeline.reached_start = true;
    (app, commands)
}

/// What was asked of the worker about sounds to transcribe.
fn asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if matches!(
            command,
            MatrixCmd::FetchSpeech { .. } | MatrixCmd::CancelSpeech { .. }
        ) {
            seen.push(command.describe());
        }
    }
    seen
}

fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(text, _)| text.as_str())
}

fn select(app: &mut App, index: usize) {
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(index);
}

fn note(app: &App, event: &str, kind: NoteKind) -> Option<NoteState> {
    app.notes().get(event, kind).map(|note| note.state.clone())
}

/// The worker's answer with the sound's file; the program's request, as the event
/// loop would take it (once it made the converted sound's file, as the shell does).
fn fetched(app: &mut App, id: u64, dir: &Dir) -> textcmd::Request {
    let file = TempAudio::create(dir.0.as_path(), Some("audio/ogg"), b"OggS").unwrap();
    app.on_matrix(MatrixEvent::SpeechFetched {
        id,
        result: Ok(file),
    });
    for request in app.take_wav_requests() {
        let wav = TempAudio::create(&request.dir, Some("audio/wav"), &[]);
        app.on_wav_file(request, wav);
    }
    let mut starts = app.take_note_starts();
    assert_eq!(starts.len(), 1);
    starts.remove(0)
}

fn wrote(app: &mut App, id: u64, text: &str) {
    app.on_note_done(Done {
        id,
        result: Ok(Output {
            text: text.to_owned(),
            truncated: false,
        }),
    });
}

fn args(step: &textcmd::Step) -> Vec<String> {
    step.command
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    format!("{}", terminal.backend())
}

#[test]
fn the_file_for_the_converted_sound_is_asked_of_the_shell() {
    let dir = Dir::new("notes-wav");
    let (mut app, _commands) = app_with(vec![voice("v1")], &dir, true);
    let sounds = |dir: &Dir| std::fs::read_dir(dir.0.as_path()).unwrap().count();
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    let file = TempAudio::create(dir.0.as_path(), Some("audio/ogg"), b"OggS").unwrap();
    app.on_matrix(MatrixEvent::SpeechFetched {
        id: 1,
        result: Ok(file),
    });
    // The app makes no file: the shell does, in the folder of sounds.
    assert_eq!(sounds(&dir), 1);
    let mut wavs = app.take_wav_requests();
    assert_eq!(wavs.len(), 1);
    assert_eq!((wavs[0].id, wavs[0].dir.as_path()), (1, dir.0.as_path()));
    assert!(app.take_note_starts().is_empty());
    // It could not: the note says so, and the fetched sound goes.
    app.on_wav_file(wavs.remove(0), Err(std::io::Error::other("no room for it")));
    assert_eq!(
        note(&app, "$v1", NoteKind::Transcript),
        Some(NoteState::Failed("it could not be put into a file".into()))
    );
    assert!(app.take_note_starts().is_empty());
    assert_eq!(sounds(&dir), 0);

    // Stopped while the file is made: nothing is asked any more, nothing starts,
    // and a file made after all goes with the answer.
    app.perform(Action::Transcribe);
    let file = TempAudio::create(dir.0.as_path(), Some("audio/ogg"), b"OggS").unwrap();
    app.on_matrix(MatrixEvent::SpeechFetched {
        id: 2,
        result: Ok(file),
    });
    app.on_event(key(KeyCode::Esc));
    assert_eq!(note(&app, "$v1", NoteKind::Transcript), None);
    assert!(app.take_wav_requests().is_empty());
    assert_eq!(sounds(&dir), 0);
    let late = TempAudio::create(dir.0.as_path(), Some("audio/wav"), &[]).unwrap();
    app.on_wav_file(
        WavRequest {
            id: 2,
            dir: dir.0.clone(),
        },
        Ok(late),
    );
    assert!(app.take_note_starts().is_empty());
    assert_eq!(sounds(&dir), 0);
}

#[test]
fn a_voice_message_is_fetched_converted_and_transcribed_under_it() {
    let dir = Dir::new("notes-transcribe");
    let (mut app, mut commands) = app_with(vec![text("t", "hi"), voice("v1")], &dir, true);
    select(&mut app, 1);
    assert_eq!(app.note_caps().transcribe, NoteOffer::Run);
    app.on_event(key(KeyCode::Char('W')));
    assert_eq!(asked(&mut commands), ["FetchSpeech(run 1)"]);
    assert_eq!(
        note(&app, "$v1", NoteKind::Transcript),
        Some(NoteState::Running)
    );
    assert_eq!(app.note_caps().transcribe, NoteOffer::Stop);
    assert!(screen(&mut app, 100, 30).contains("transcribing…"));
    // Nothing is started before the file is there.
    assert!(app.take_note_starts().is_empty());

    let request = fetched(&mut app, 1, &dir);
    assert_eq!(request.id, 1);
    // ffmpeg writes a WAV next to the fetched file, whisper-cli reads that; both
    // files go with the run.
    assert_eq!(request.steps.len(), 2);
    assert_eq!(request.files.len(), 2);
    let sound = request.files[0].path().to_string_lossy().into_owned();
    let wav = request.files[1].path().to_string_lossy().into_owned();
    assert!(request.files[1].path().starts_with(dir.0.as_path()));
    let convert = args(&request.steps[0]);
    assert!(request.steps[0].command.program.ends_with("ffmpeg"));
    assert!(convert.contains(&sound) && convert.last() == Some(&wav));
    assert!(convert.windows(2).any(|pair| pair == ["-ar", "16000"]));
    let whisper = args(&request.steps[1]);
    assert!(request.steps[1].command.program.ends_with("whisper-cli"));
    assert_eq!(whisper.last(), Some(&wav));
    assert!(
        whisper
            .windows(2)
            .any(|pair| pair == ["-m", "/nonexistent/model.bin"])
    );
    assert!(
        request
            .steps
            .iter()
            .all(|step| step.command.stdin.is_none())
    );

    // whisper-cli writes a line per stretch of speech: one paragraph of it.
    wrote(&mut app, 1, "\n Hello there.\n General Kenobi.\n");
    assert_eq!(
        note(&app, "$v1", NoteKind::Transcript),
        Some(NoteState::Done("Hello there. General Kenobi.".into()))
    );
    let shown = screen(&mut app, 100, 30);
    assert!(
        shown.contains("┊ transcript: Hello there. General Kenobi."),
        "{shown}"
    );
    assert!(shown.contains("W hide transcript"), "{shown}");
    // Nothing was sent to the room, and nothing more asked of the worker.
    assert!(commands.try_recv().is_err());
}

#[test]
fn without_ffmpeg_the_file_goes_to_whisper_as_it_is() {
    let dir = Dir::new("notes-direct");
    let (mut app, _commands) = app_with(vec![voice("v1")], &dir, false);
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    let request = fetched(&mut app, 1, &dir);
    assert_eq!(request.steps.len(), 1);
    assert_eq!(request.files.len(), 1);
    let sound = request.files[0].path().to_string_lossy().into_owned();
    assert_eq!(args(&request.steps[0]).last(), Some(&sound));
}

#[test]
fn the_same_key_again_hides_and_shows_without_running_anything() {
    let dir = Dir::new("notes-hide");
    let (mut app, mut commands) = app_with(vec![voice("v1")], &dir, true);
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    fetched(&mut app, 1, &dir);
    wrote(&mut app, 1, "spoken words");
    assert_eq!(asked(&mut commands), ["FetchSpeech(run 1)"]);

    app.on_event(key(KeyCode::Char('W')));
    assert_eq!(app.note_caps().transcribe, NoteOffer::Show);
    assert!(!screen(&mut app, 100, 30).contains("spoken words"));
    app.on_event(key(KeyCode::Char('W')));
    assert_eq!(app.note_caps().transcribe, NoteOffer::Hide);
    assert!(screen(&mut app, 100, 30).contains("spoken words"));
    assert!(asked(&mut commands).is_empty());
    assert!(app.take_note_starts().is_empty());

    // It stays with its message when another room is opened and this one again.
    app.active = 1;
    app.timeline.selected = None;
    assert!(!screen(&mut app, 100, 30).contains("spoken words"));
    app.active = 0;
    app.row_cache = None;
    assert!(screen(&mut app, 100, 30).contains("spoken words"));
}

#[test]
fn a_message_is_translated_by_the_users_command_into_the_set_language() {
    let dir = Dir::new("notes-translate");
    let (mut app, mut commands) =
        app_with(vec![text("t", "Guten Morgen"), voice("v1")], &dir, true);
    app.notes.translate_language = " fr ".to_owned();
    select(&mut app, 0);
    assert_eq!(app.note_caps().translate, NoteOffer::Run);
    // A text message is not transcribed.
    assert_eq!(app.note_caps().transcribe, NoteOffer::NotThis);
    app.on_event(key(KeyCode::Char('L')));
    let mut starts = app.take_note_starts();
    assert_eq!(starts.len(), 1);
    let request = starts.remove(0);
    assert_eq!(request.steps.len(), 1);
    assert!(request.files.is_empty());
    let command = &request.steps[0].command;
    // The text on its standard input; the language as a variable and where the
    // command line says `{lang}`.
    assert_eq!(command.stdin.as_deref(), Some("Guten Morgen".as_bytes()));
    assert_eq!(command.env, [("MATRIX_RAT_TRANSLATE_TO", "fr".to_owned())]);
    assert_eq!(args(&request.steps[0]), ["-c", "cat", "fr"]);
    assert_eq!(
        note(&app, "$t", NoteKind::Translation),
        Some(NoteState::Running)
    );
    assert!(screen(&mut app, 100, 30).contains("translating…"));

    // A translation keeps its lines; what the program writes is made safe.
    wrote(&mut app, request.id, "Bonjour\u{1b}[2J\n\nà tous\n");
    assert_eq!(
        note(&app, "$t", NoteKind::Translation),
        Some(NoteState::Done("Bonjour[2J\nà tous".into()))
    );
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("┊ translation: Bonjour[2J"), "{shown}");
    assert!(shown.contains("L hide translation"), "{shown}");
    // Nothing went to the worker: not a word of it is sent anywhere by the app.
    assert!(commands.try_recv().is_err());
}

#[test]
fn what_is_translated_is_the_text_the_caption_or_the_transcript() {
    let dir = Dir::new("notes-what");
    let mut captioned = voice("v2");
    captioned.body.push_str("\nhör mal");
    let redacted = Message {
        kind: MsgKind::Redacted,
        ..text("r", "Message deleted")
    };
    let undecryptable = Message {
        kind: MsgKind::Undecryptable,
        ..text("u", "Unable to decrypt")
    };
    let unsent = Message {
        state: SendState::Sending,
        ..text("s", "not yet")
    };
    let (mut app, _commands) = app_with(
        vec![
            voice("v1"),
            captioned,
            redacted,
            undecryptable,
            unsent,
            text("e", "neuer Text"),
        ],
        &dir,
        true,
    );
    let offer = |app: &App, index: usize| {
        app.note_offer(&app.rooms[0].messages[index], NoteKind::Translation)
    };
    // A voice message without a caption: only once it has a transcript.
    assert_eq!(offer(&app, 0), NoteOffer::NotThis);
    assert_eq!(offer(&app, 1), NoteOffer::Run);
    assert_eq!(offer(&app, 2), NoteOffer::NotThis);
    assert_eq!(offer(&app, 3), NoteOffer::NotThis);
    assert_eq!(offer(&app, 4), NoteOffer::NotThis);
    assert_eq!(offer(&app, 5), NoteOffer::Run);
    select(&mut app, 2);
    app.perform(Action::Translate);
    assert_eq!(toast(&app), "This message has no text to translate");
    assert!(app.take_note_starts().is_empty());

    // The caption, without the file's line.
    select(&mut app, 1);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    assert_eq!(
        request.steps[0].command.stdin.as_deref(),
        Some("hör mal".as_bytes())
    );

    // The transcript of the first, once it is there.
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    fetched(&mut app, 2, &dir);
    wrote(&mut app, 2, "gesprochene Worte");
    assert_eq!(offer(&app, 0), NoteOffer::Run);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    assert_eq!(
        request.steps[0].command.stdin.as_deref(),
        Some("gesprochene Worte".as_bytes())
    );
}

#[test]
fn esc_and_the_key_again_stop_what_runs() {
    let dir = Dir::new("notes-stop");
    let (mut app, mut commands) = app_with(vec![voice("v1"), text("t", "hallo")], &dir, true);
    // While the file is fetched: the worker is told, a late answer is dropped.
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(
        asked(&mut commands),
        ["FetchSpeech(run 1)", "CancelSpeech(run 1)"]
    );
    assert_eq!(note(&app, "$v1", NoteKind::Transcript), None);
    assert_eq!(app.focus, Pane::Timeline);
    let late = TempAudio::create(dir.0.as_path(), None, b"x").unwrap();
    let late_path = late.path().to_owned();
    app.on_matrix(MatrixEvent::SpeechFetched {
        id: 1,
        result: Ok(late),
    });
    assert!(app.take_note_starts().is_empty());
    assert!(!late_path.exists());

    // While the program runs: it is told to stop, and its last word is dropped.
    app.perform(Action::Transcribe);
    let mut request = fetched(&mut app, 2, &dir);
    app.on_event(key(KeyCode::Char('W')));
    assert_eq!(request.cancel.try_recv(), Ok(()));
    assert_eq!(note(&app, "$v1", NoteKind::Transcript), None);
    wrote(&mut app, 2, "too late");
    assert_eq!(note(&app, "$v1", NoteKind::Transcript), None);

    // A program not started yet is not started at all.
    select(&mut app, 1);
    app.perform(Action::Translate);
    app.on_event(key(KeyCode::Esc));
    assert!(app.take_note_starts().is_empty());
    assert_eq!(note(&app, "$t", NoteKind::Translation), None);
    // With nothing running, Esc does what it always did.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Composer);

    // The app ends: everything is stopped.
    select(&mut app, 1);
    app.perform(Action::Translate);
    let mut request = app.take_note_starts().remove(0);
    app.stop_notes();
    assert_eq!(request.cancel.try_recv(), Ok(()));
    assert_eq!(app.notes().running(), 0);
}

#[test]
fn one_program_per_message_and_two_at_once() {
    let dir = Dir::new("notes-limit");
    let mut captioned = voice("v1");
    captioned.body.push_str("\nhör mal");
    let (mut app, mut commands) = app_with(
        vec![captioned, text("a", "eins"), text("b", "zwei")],
        &dir,
        true,
    );
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    // The same message again, for the other kind: not while one runs for it.
    app.perform(Action::Translate);
    assert!(toast(&app).contains("already runs for this message"));
    assert_eq!(note(&app, "$v1", NoteKind::Translation), None);

    select(&mut app, 1);
    app.perform(Action::Translate);
    assert_eq!(app.take_note_starts().len(), 1);
    select(&mut app, 2);
    app.perform(Action::Translate);
    assert!(toast(&app).contains("2 programs run already"));
    assert!(app.take_note_starts().is_empty());
    assert_eq!(note(&app, "$b", NoteKind::Translation), None);
    assert_eq!(asked(&mut commands), ["FetchSpeech(run 1)"]);

    // One ends: there is room again.
    wrote(&mut app, 2, "one");
    app.perform(Action::Translate);
    assert_eq!(app.take_note_starts().len(), 1);
}

#[test]
fn a_failure_is_said_under_the_message_and_can_be_tried_again() {
    let dir = Dir::new("notes-fail");
    let (mut app, mut commands) = app_with(vec![voice("v1"), text("t", "hallo")], &dir, true);
    let failed = |app: &App, event: &str, kind| match note(app, event, kind) {
        Some(NoteState::Failed(why)) => why,
        other => panic!("{other:?}"),
    };
    // The download fails: the worker's words are our own, and shown.
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    app.on_matrix(MatrixEvent::SpeechFetched {
        id: 1,
        result: Err("it could not be fetched".into()),
    });
    assert_eq!(
        failed(&app, "$v1", NoteKind::Transcript),
        "it could not be fetched"
    );
    assert!(screen(&mut app, 100, 30).contains("┊ transcript: it could not be fetched"));
    // Again: it runs again.
    assert_eq!(app.note_caps().transcribe, NoteOffer::Run);
    app.perform(Action::Transcribe);
    assert_eq!(
        asked(&mut commands),
        ["FetchSpeech(run 1)", "FetchSpeech(run 2)"]
    );
    fetched(&mut app, 2, &dir);
    app.on_note_done(Done {
        id: 2,
        result: Err(Failure::Exit(Some(3))),
    });
    assert!(failed(&app, "$v1", NoteKind::Transcript).contains('3'));

    select(&mut app, 1);
    for (result, said) in [
        (Err(Failure::TimedOut), "long"),
        (Err(Failure::Start), "start"),
        (
            Ok(Output {
                text: " \n".into(),
                truncated: false,
            }),
            "no text",
        ),
    ] {
        app.perform(Action::Translate);
        let request = app.take_note_starts().remove(0);
        app.on_note_done(Done {
            id: request.id,
            result,
        });
        let why = failed(&app, "$t", NoteKind::Translation);
        assert!(why.contains(said), "{why}");
    }
    // Stopped by the user: nothing is left to say.
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    app.on_note_done(Done {
        id: request.id,
        result: Err(Failure::Cancelled),
    });
    assert_eq!(note(&app, "$t", NoteKind::Translation), None);
}

#[test]
fn a_file_too_large_for_the_player_is_not_fetched() {
    let dir = Dir::new("notes-large");
    let mut large = voice("v1");
    if let Some(file) = &mut large.file {
        file.size = Some(crate::audio::MAX_FILE + 1);
    }
    let (mut app, mut commands) = app_with(vec![large], &dir, true);
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    assert!(toast(&app).contains("too large to transcribe"));
    assert!(asked(&mut commands).is_empty());
    assert!(app.notes().is_empty());
}

#[test]
fn nothing_is_offered_until_it_is_set_up() {
    let (mut app, mut commands) = bare_app(vec![voice("v1"), text("t", "hallo")]);
    select(&mut app, 0);
    assert!(matches!(
        app.note_caps().transcribe,
        NoteOffer::Unavailable(why) if why.contains("whisper-cli")
    ));
    select(&mut app, 1);
    assert!(matches!(
        app.note_caps().translate,
        NoteOffer::Unavailable(why) if why.contains("translate_command")
    ));
    // No hint, no button, no entry in the message's menu.
    let shown = screen(&mut app, 100, 30);
    assert!(
        !shown.contains("transcribe") && !shown.contains("translate"),
        "{shown}"
    );
    app.perform(Action::ContextMenu);
    let shown = screen(&mut app, 100, 30);
    assert!(
        !shown.contains("Translate") && !shown.contains("Transcribe"),
        "{shown}"
    );
    app.modal = None;
    // The key says why, and nothing runs.
    app.on_event(key(KeyCode::Char('L')));
    assert!(toast(&app).starts_with("Translating is not set up: "));
    select(&mut app, 0);
    app.on_event(key(KeyCode::Char('W')));
    assert!(toast(&app).starts_with("Transcribing is not set up: "));
    assert!(app.take_note_starts().is_empty());
    assert!(asked(&mut commands).is_empty());
    assert!(app.notes().is_empty());
    // The palette has both, greyed, with the reason.
    let context = app.palette_context();
    assert!(!context.notes.transcribe.possible());
    assert!(!context.notes.translate.possible());
    app.toast = None;
    app.perform(Action::OpenPalette);
    for letter in "Translate message".chars() {
        app.on_event(key(KeyCode::Char(letter)));
    }
    let shown = screen(&mut app, 120, 30);
    assert!(
        shown.contains("Translate message (set translate_command"),
        "{shown}"
    );
    // So are the two that make one again, also where a finished one is there from before.
    let set_up = |app: &App| {
        let notes = app.note_caps();
        [notes.transcribe_again, notes.translate_again]
            .map(|offer| !matches!(offer, NoteOffer::Unavailable(_)))
    };
    assert_eq!(set_up(&app), [false, false]);
    for (at, event, kind) in [
        (0, "$v1", NoteKind::Transcript),
        (1, "$t", NoteKind::Translation),
    ] {
        let message = app.messages()[at].clone();
        let source = app.note_source(&message, kind).unwrap_or(0);
        let done = NoteState::Done("Guten Tag".into());
        app.notes.notes.set_from(event, kind, done, source);
        app.timeline.selected = Some(at);
        assert_eq!(app.note_offer(&message, kind), NoteOffer::Hide);
        assert_eq!(set_up(&app), [false, false]);
    }
}

/// A one-row message with "(edited)" after its text still has its button there (the
/// blank in front of the remark is not a read marker's); with a read marker at the
/// row's end, the button stays to the left of it.
#[test]
fn a_remark_after_a_one_row_message_leaves_room_for_its_button() {
    use crate::model::{ReadBy, Reader};
    let dir = Dir::new("notes-remark");
    let mut edited = text("e", "Guten Morgen");
    edited.edited = true;
    let (mut app, _commands) = app_with(vec![edited], &dir, true);
    select(&mut app, 0);
    let row = |shown: &str| {
        shown
            .lines()
            .find(|line| line.contains("Guten Morgen"))
            .map(str::to_owned)
            .unwrap_or_else(|| panic!("{shown}"))
    };
    let shown = screen(&mut app, 100, 30);
    let edited = row(&shown);
    assert!(
        edited.contains("Guten Morgen (edited)") && edited.contains(" translate "),
        "{shown}"
    );

    app.rooms[0].messages[0].read_by = ReadBy {
        readers: vec![Reader {
            name: "carol".into(),
            ..Reader::default()
        }],
        total: 1,
    };
    app.timeline_rev += 1;
    let shown = screen(&mut app, 100, 30);
    let marked = row(&shown);
    let (button, tick) = (marked.find(" translate "), marked.find("✓ carol"));
    assert!(
        button.is_some() && tick.is_some() && button < tick,
        "{shown}"
    );
    // Two blanks between them, as between a row's text and its marker.
    assert!(marked.contains(" translate   ✓ carol"), "{shown}");
}

/// A message that is a code block has its button on the block's first row, to the
/// left of "copy" and two blanks from it: nothing is painted over the label.
#[test]
fn a_button_on_a_code_blocks_row_stays_left_of_copy() {
    let dir = Dir::new("notes-copy");
    let mut code = text("c", "Guten Morgen");
    code.html = Some("<pre><code>Guten Morgen\n</code></pre>".into());
    let (mut app, _commands) = app_with(vec![code], &dir, true);
    select(&mut app, 0);
    let shown = screen(&mut app, 100, 30);
    let row = shown
        .lines()
        .find(|line| line.contains("Guten Morgen"))
        .unwrap_or_else(|| panic!("{shown}"));
    let (button, copy) = (row.find(" translate "), row.find("copy"));
    assert!(
        button.is_some() && copy.is_some() && button < copy,
        "{shown}"
    );
    assert!(row.contains(" translate   copy"), "{shown}");
}

#[test]
fn the_buttons_on_a_message_do_what_the_keys_do() {
    let dir = Dir::new("notes-buttons");
    let (mut app, mut commands) = app_with(
        vec![text("t", "Guten Morgen"), voice("v1"), text("u", "zwei")],
        &dir,
        true,
    );
    // Nothing selected: the voice message has its button, the texts have none.
    app.timeline.selected = None;
    app.focus = Pane::Composer;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let shown = format!("{}", terminal.backend());
    assert_eq!(shown.matches(" transcribe ").count(), 1, "{shown}");
    assert!(!shown.contains(" translate "), "{shown}");
    let spot = |app: &App, kind| {
        (0..30u16)
            .flat_map(|row| (0..100u16).map(move |column| (column, row)))
            .find(|(column, row)| {
                matches!(app.hits.at(*column, *row), Some(HitId::NoteButton(_, k)) if k == kind)
            })
    };
    let click = |app: &mut App, (column, row): (u16, u16)| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    };
    let at = spot(&app, NoteKind::Transcript).expect("a button on the voice message");
    assert_eq!(spot(&app, NoteKind::Translation), None);
    click(&mut app, at);
    assert_eq!(asked(&mut commands), ["FetchSpeech(run 1)"]);
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(app.focus, Pane::Timeline);

    // A selected text message has the button that translates.
    select(&mut app, 0);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let shown = format!("{}", terminal.backend());
    assert!(shown.contains(" translate "), "{shown}");
    // The voice message's now stops.
    assert!(shown.contains(" stop "), "{shown}");
    let at = spot(&app, NoteKind::Translation).expect("a button on the selected text");
    click(&mut app, at);
    assert_eq!(app.take_note_starts().len(), 1);
    assert_eq!(
        note(&app, "$t", NoteKind::Translation),
        Some(NoteState::Running)
    );
}

#[test]
fn the_menu_of_a_message_offers_both() {
    let dir = Dir::new("notes-menu");
    let mut captioned = voice("v1");
    captioned.body.push_str("\nhör mal");
    let (mut app, _commands) = app_with(vec![captioned], &dir, true);
    select(&mut app, 0);
    app.perform(Action::ContextMenu);
    let shown = screen(&mut app, 100, 40);
    assert!(
        shown.contains("Transcribe") && shown.contains("Translate"),
        "{shown}"
    );
    app.modal = None;
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "listen");
    app.perform(Action::ContextMenu);
    let shown = screen(&mut app, 100, 40);
    assert!(shown.contains("Hide translation"), "{shown}");
}

#[test]
fn notes_are_kept_in_a_private_file_only_when_the_setting_says_so() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("notes-keep");
    let file = dir.0.as_path().join("notes.json");
    let owner = "@alice:example.org";
    let (mut app, _commands) = app_with(vec![text("t", "Guten Morgen")], &dir, true);
    assert!(!app.notes.keep, "session only unless asked");
    app.set_note_paths(dir.0.as_path().to_owned(), file.clone());
    app.load_notes(owner);
    select(&mut app, 0);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "Good morning");
    assert!(!file.exists());

    // Switched on: what there is goes into the file, for the user only.
    app.toggle_keep_notes();
    assert!(app.notes.keep);
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("Good morning")
    );

    // The next start reads it only after LoggedIn names the same owner.
    let (mut next, _commands) = app_with(vec![text("t", "Guten Morgen")], &dir, true);
    next.notes.keep = true;
    next.set_note_paths(dir.0.as_path().to_owned(), file.clone());
    assert!(
        next.notes().is_empty(),
        "notes must not load before LoggedIn"
    );
    next.on_matrix(MatrixEvent::LoggedIn {
        user_id: owner.to_owned(),
    });
    assert_eq!(
        note(&next, "$t", NoteKind::Translation),
        Some(NoteState::Done("Good morning".into()))
    );
    // Hiding is kept too.
    select(&mut next, 0);
    next.perform(Action::Translate);
    assert_eq!(next.note_caps().translate, NoteOffer::Show);
    let (mut third, _commands) = app_with(vec![text("t", "Guten Morgen")], &dir, true);
    third.notes.keep = true;
    third.set_note_paths(dir.0.as_path().to_owned(), file.clone());
    third.on_matrix(MatrixEvent::LoggedIn {
        user_id: owner.to_owned(),
    });
    select(&mut third, 0);
    assert_eq!(third.note_caps().translate, NoteOffer::Show);

    // C8-8: a file a newer matrix-rat wrote is said, and not written over.
    let newer = format!(r#"{{"version":2,"owner":"{owner}","notes":[]}}"#);
    std::fs::write(&file, &newer).unwrap();
    let (mut fourth, _commands) = app_with(vec![text("t", "Guten Morgen")], &dir, true);
    fourth.notes.keep = true;
    fourth.set_note_paths(dir.0.as_path().to_owned(), file.clone());
    fourth.on_matrix(MatrixEvent::LoggedIn {
        user_id: owner.to_owned(),
    });
    assert_eq!(
        fourth.toast.as_ref().map(|(text, _)| text.as_str()),
        Some(crate::notes::NOTES_NEWER)
    );
    select(&mut fourth, 0);
    fourth.perform(Action::Translate);
    let request = fourth.take_note_starts().remove(0);
    wrote(&mut fourth, request.id, "Good morning");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), newer);

    // Switched off: the file goes, the notes of the session stay.
    third.toggle_keep_notes();
    assert!(!file.exists());
    assert!(!third.notes().is_empty());
    // And a file left behind is removed by a start with the setting off.
    std::fs::write(&file, "{}").unwrap();
    let (mut off, _commands) = app_with(Vec::new(), &dir, true);
    off.set_note_paths(dir.0.as_path().to_owned(), file.clone());
    assert!(!file.exists());
    assert!(off.notes().is_empty());
}

#[test]
fn the_settings_show_what_is_found_and_never_run_anything() {
    let (mut app, _commands) = bare_app(Vec::new());
    assert_eq!(app.notes.translate_text(), "(not set)");
    assert!(app.notes.transcribe_text().starts_with("auto: "));
    app.set_translate_command("no-such-translator-x --to {lang}");
    assert!(app.notes.translate_text().ends_with("(not found)"));
    assert!(toast(&app).starts_with("Translating is not offered"));
    app.set_translate_command("sh -c cat");
    assert_eq!(app.notes.translate_text(), "sh -c cat");
    assert!(toast(&app).contains("translated into en"));
    app.set_translate_language("  Brazilian Portuguese ");
    assert_eq!(app.notes.translate_language, "Brazilian Portuguese");
    // Nothing typed: the default again.
    app.set_translate_language(" ");
    assert_eq!(app.notes.translate_language, "en");
    app.set_transcribe_command("no-such-transcriber-x");
    assert!(app.notes.transcribe_text().ends_with("(not found)"));
    app.set_transcribe_command("sh");
    assert_eq!(app.notes.transcribe_text(), "sh");
    assert!(toast(&app).contains("your command"));
    app.set_transcribe_command(" AUTO ");
    assert_eq!(app.notes.transcribe_command, "auto");
    // Debug output says nothing of the commands, owner, or files.
    app.load_notes("@alice:example.org");
    app.set_translate_command("sh -c 'secret-key' /home/alice");
    app.set_transcribe_model("/home/alice/model.bin");
    let shown = format!("{:?}", app.notes);
    assert!(
        !shown.contains("secret-key") && !shown.contains("alice"),
        "{shown}"
    );
}

#[test]
fn a_logout_stops_everything_forgets_the_notes_and_removes_their_file() {
    let dir = Dir::new("notes-logout");
    let file = dir.0.join("notes.json");
    let owner = "@alice:example.org";
    let (mut app, mut commands) = app_with(
        vec![voice("v1"), text("t", "hallo"), text("u", "zwei")],
        &dir,
        true,
    );
    app.notes.keep = true;
    app.set_note_paths(dir.0.clone(), file.clone());
    app.load_notes(owner);
    // One finished and kept, one whose sound is on its way, one whose program runs.
    select(&mut app, 2);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "two");
    assert!(file.exists());
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    select(&mut app, 1);
    app.perform(Action::Translate);
    let mut running = app.take_note_starts().remove(0);
    assert_eq!(app.notes.runs.len(), 2);

    // Soft logout (NeedReauth): stops running programs and clears memory, but keeps
    // notes.json on disk so the same account gets its kept notes back after reauth.
    app.on_matrix(MatrixEvent::NeedReauth {
        target: crate::matrix::ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: owner.into(),
            device_id: "DEV1".into(),
            kind: crate::matrix::ReauthKind::Password,
            client_id: None,
        },
        reason: "session expired".into(),
    });
    assert!(app.notes().is_empty());
    assert!(
        app.notes.runs.is_empty(),
        "nothing counts against the limit"
    );
    assert!(app.take_note_starts().is_empty());
    assert_eq!(running.cancel.try_recv(), Ok(()));
    assert!(asked(&mut commands).contains(&"CancelSpeech(run 2)".to_owned()));
    assert!(file.exists(), "soft logout keeps notes.json on disk");
    // Answers that come after all are for nobody.
    let late = TempAudio::create(dir.0.as_path(), None, b"x").unwrap();
    app.on_matrix(MatrixEvent::SpeechFetched {
        id: 2,
        result: Ok(late),
    });
    wrote(&mut app, 3, "too late");
    assert!(app.notes().is_empty());
    assert!(app.take_note_starts().is_empty());

    // Re-authenticating as the same account reloads kept notes.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: owner.into(),
    });
    assert_eq!(
        note(&app, "$u", NoteKind::Translation),
        Some(NoteState::Done("two".into()))
    );

    // NeedLogin (full logout / no session): clears memory AND removes notes.json.
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(app.notes().is_empty());
    assert!(!file.exists(), "NeedLogin removes notes.json");
}

/// A file that is not to be written over is the first account's, and goes with it: the next
/// one's notes are kept as soon as it wants that.
#[test]
fn the_next_account_keeps_its_notes_where_the_last_ones_file_was_not_to_be_touched() {
    let dir = Dir::new("notes-next");
    let file = dir.0.join("notes.json");
    std::fs::write(
        &file,
        r#"{"version":2,"owner":"@alice:example.org","notes":[]}"#,
    )
    .unwrap();
    let (mut app, _commands) = app_with(Vec::new(), &dir, true);
    app.notes.keep = true;
    app.set_note_paths(dir.0.clone(), file.clone());
    let log_in = |app: &mut App, user_id: &str| {
        let user_id = user_id.to_owned();
        app.on_matrix(MatrixEvent::LoggedIn { user_id });
    };
    log_in(&mut app, "@alice:example.org");
    assert_eq!(toast(&app), crate::notes::NOTES_NEWER);
    // Alice wants none kept any more, and logs out.
    app.toggle_keep_notes();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(!file.exists());

    log_in(&mut app, "@bob:example.org");
    let done = NoteState::Done("two".into());
    app.notes.notes.set("$u", NoteKind::Translation, done);
    app.toggle_keep_notes();
    let kept = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(kept.contains("two") && kept.contains("@bob"), "{kept}");
}

/// The notes of `alice`, wanted kept, whose file a newer matrix-rat wrote.
fn with_a_newer_file(dir: &Dir) -> (App, PathBuf) {
    let file = dir.0.join("notes.json");
    std::fs::write(&file, NEWER).unwrap();
    let (mut app, _commands) = app_with(Vec::new(), dir, true);
    app.notes.keep = true;
    app.set_note_paths(dir.0.clone(), file.clone());
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    assert_eq!(toast(&app), crate::notes::NOTES_NEWER);
    let done = NoteState::Done("two".into());
    app.notes.notes.set("$u", NoteKind::Translation, done);
    (app, file)
}

const NEWER: &str = r#"{"version":2,"owner":"@alice:example.org","notes":[]}"#;

/// Without "keep notes" the file goes, and with it what was not to be written over.
#[test]
fn notes_wanted_kept_again_are_kept_where_the_file_was_not_to_be_touched() {
    let dir = Dir::new("notes-again");
    let (mut app, file) = with_a_newer_file(&dir);
    app.toggle_keep_notes();
    assert!(!file.exists());
    app.toggle_keep_notes();
    let kept = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(kept.contains("two") && kept.contains("@alice"), "{kept}");
}

#[test]
fn a_file_of_notes_that_cannot_be_removed_is_still_not_written_over() {
    let dir = Dir::new("notes-stuck");
    let (mut app, file) = with_a_newer_file(&dir);
    // A folder in its place cannot be removed as a file.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    app.toggle_keep_notes();
    let told = "The file of notes could not be written or removed";
    assert_eq!(toast(&app), told);
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, NEWER).unwrap();
    app.toggle_keep_notes();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), NEWER);
}

#[test]
fn a_start_that_could_not_open_the_session_keeps_the_notes_file() {
    let dir = Dir::new("notes-blocked");
    let file = dir.0.join("notes.json");
    let owner = "@alice:example.org";
    let (mut app, _commands) = app_with(vec![text("u", "zwei")], &dir, true);
    app.notes.keep = true;
    app.set_note_paths(dir.0.clone(), file.clone());
    app.load_notes(owner);
    select(&mut app, 0);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "two");
    assert!(file.exists());
    // The keyring was locked at this start: the session has not ended, and its
    // kept notes stay for when it opens.
    app.on_matrix(MatrixEvent::Blocked {
        hold: crate::matrix::Hold::Keyring,
        reason: "System keyring is locked.".into(),
    });
    assert!(app.notes().is_empty());
    assert!(file.exists(), "a blocked start keeps notes.json");
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: owner.into(),
    });
    assert_eq!(
        note(&app, "$u", NoteKind::Translation),
        Some(NoteState::Done("two".into()))
    );
}

#[test]
fn a_deleted_message_loses_its_notes_here_and_in_the_file() {
    let dir = Dir::new("notes-deleted");
    let file = dir.0.join("notes.json");
    let mut captioned = voice("v1");
    captioned.body.push_str("\nhör mal");
    let (mut app, _commands) = app_with(vec![captioned, text("t", "bleibt")], &dir, true);
    app.notes.keep = true;
    app.set_note_paths(dir.0.clone(), file.clone());
    app.load_notes("@alice:example.org");
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    fetched(&mut app, 1, &dir);
    wrote(&mut app, 1, "geheime Worte");
    select(&mut app, 1);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "stays");
    // A translation of the first is being made when it is deleted.
    select(&mut app, 0);
    app.perform(Action::Translate);
    let mut running = app.take_note_starts().remove(0);
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("geheime Worte")
    );

    let mut messages = app.rooms[0].messages.clone();
    messages[0] = Message {
        kind: MsgKind::Redacted,
        ..text("v1", "Message deleted")
    };
    // Until the app has heard of it, nothing of the note is drawn already.
    app.rooms[0].messages = messages.clone();
    app.timeline_rev += 1;
    assert!(!screen(&mut app, 100, 30).contains("geheime Worte"));
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!alpha".into(),
        generation: app.generation,
        messages,
        reached_start: true,
        detached: None,
    });
    assert_eq!(note(&app, "$v1", NoteKind::Transcript), None);
    assert_eq!(note(&app, "$v1", NoteKind::Translation), None);
    assert_eq!(running.cancel.try_recv(), Ok(()));
    assert!(app.notes.runs.is_empty());
    let kept = std::fs::read_to_string(&file).unwrap();
    assert!(
        !kept.contains("geheime Worte") && kept.contains("stays"),
        "{kept}"
    );
    let shown = screen(&mut app, 100, 30);
    assert!(
        !shown.contains("geheime Worte") && shown.contains("stays"),
        "{shown}"
    );
    // And nothing is offered on it.
    let deleted = app.rooms[0].messages[0].clone();
    assert_eq!(
        app.note_offer(&deleted, NoteKind::Transcript),
        NoteOffer::NotThis
    );
    assert_eq!(
        app.note_offer(&deleted, NoteKind::Translation),
        NoteOffer::NotThis
    );
}

#[test]
fn a_note_of_an_edited_message_or_another_language_is_stale_and_made_anew() {
    let dir = Dir::new("notes-stale");
    let (mut app, _commands) = app_with(vec![text("t", "Guten Morgen")], &dir, true);
    select(&mut app, 0);
    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "Good morning");
    assert_eq!(app.note_caps().translate, NoteOffer::Hide);
    assert!(app.note_caps().translate_again.possible());
    assert!(screen(&mut app, 100, 30).contains("Good morning"));

    // Edited: the translation is of a text that is no more. It is not shown, and
    // the key translates the new text instead of hiding the old translation.
    app.rooms[0].messages[0].body = "Guten Abend".into();
    app.rooms[0].messages[0].edited = true;
    app.timeline_rev += 1;
    assert_eq!(app.note_caps().translate, NoteOffer::Run);
    assert!(!app.note_caps().translate_again.possible());
    assert!(!screen(&mut app, 100, 30).contains("Good morning"));
    app.on_event(key(KeyCode::Char('L')));
    let request = app.take_note_starts().remove(0);
    assert_eq!(
        request.steps[0].command.stdin.as_deref(),
        Some("Guten Abend".as_bytes())
    );
    wrote(&mut app, request.id, "Good evening");
    let shown = screen(&mut app, 100, 30);
    assert!(
        shown.contains("Good evening") && !shown.contains("Good morning"),
        "{shown}"
    );

    // Another language set: the same.
    app.set_translate_language("fr");
    assert_eq!(app.note_caps().translate, NoteOffer::Run);
    assert!(!screen(&mut app, 100, 30).contains("Good evening"));
    // Back to the language it is in: it is current again, nothing was run.
    app.set_translate_language("en");
    assert_eq!(app.note_caps().translate, NoteOffer::Hide);
    assert!(screen(&mut app, 100, 30).contains("Good evening"));
    assert!(app.take_note_starts().is_empty());
}

#[test]
fn a_finished_note_is_made_again_from_the_menu() {
    let dir = Dir::new("notes-again");
    let (mut app, mut commands) = app_with(vec![voice("v1"), text("t", "hallo")], &dir, true);
    // Nothing there yet: nothing to make again.
    select(&mut app, 1);
    assert!(!app.note_caps().translate_again.possible());
    app.perform(Action::ContextMenu);
    assert!(!screen(&mut app, 100, 40).contains("again"));
    app.modal = None;
    app.perform(Action::TranslateAgain);
    assert!(toast(&app).contains("no translation here"));
    assert!(app.take_note_starts().is_empty());

    app.perform(Action::Translate);
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "first try");
    app.perform(Action::ContextMenu);
    let shown = screen(&mut app, 100, 40);
    assert!(shown.contains("Translate again"), "{shown}");
    assert!(!shown.contains("Transcribe again"), "{shown}");
    app.modal = None;
    app.perform(Action::TranslateAgain);
    assert_eq!(
        note(&app, "$t", NoteKind::Translation),
        Some(NoteState::Running)
    );
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "second try");
    let shown = screen(&mut app, 100, 30);
    assert!(
        shown.contains("second try") && !shown.contains("first try"),
        "{shown}"
    );

    // The same for a transcript, hidden or not.
    select(&mut app, 0);
    app.perform(Action::Transcribe);
    fetched(&mut app, 3, &dir);
    wrote(&mut app, 3, "heard once");
    app.perform(Action::Transcribe);
    assert_eq!(app.note_caps().transcribe, NoteOffer::Show);
    assert!(app.note_caps().transcribe_again.possible());
    app.perform(Action::TranscribeAgain);
    assert_eq!(
        asked(&mut commands),
        ["FetchSpeech(run 3)", "FetchSpeech(run 4)"]
    );
    fetched(&mut app, 4, &dir);
    wrote(&mut app, 4, "heard twice");
    assert!(screen(&mut app, 100, 30).contains("heard twice"));

    // The palette has both, too, without a key, and what is chosen there does it.
    select(&mut app, 1);
    app.perform(Action::OpenPalette);
    for letter in "translate again".chars() {
        app.on_event(key(KeyCode::Char(letter)));
    }
    app.on_event(key(KeyCode::Enter));
    let request = app.take_note_starts().remove(0);
    wrote(&mut app, request.id, "third try");
    assert!(screen(&mut app, 100, 30).contains("third try"));
}

#[test]
fn a_button_stays_where_it_is_when_its_message_is_selected() {
    let dir = Dir::new("notes-select-pos");
    let mut captioned = voice("v1");
    captioned.body.push_str("\nhör mal");
    let (mut app, mut commands) = app_with(vec![text("t", "eins"), captioned], &dir, true);
    app.timeline.selected = None;
    app.focus = Pane::Composer;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let spots = |app: &App, kind: NoteKind| -> Vec<(u16, u16)> {
        (0..30u16)
            .flat_map(|row| (0..100u16).map(move |column| (column, row)))
            .filter(|(column, row)| {
                matches!(app.hits.at(*column, *row), Some(HitId::NoteButton(_, k)) if k == kind)
            })
            .collect()
    };
    let mouse = |app: &mut App, kind: MouseEventKind, (column, row): (u16, u16)| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    };
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    // Unselected: the button that transcribes, and no other.
    let before = spots(&app, NoteKind::Transcript);
    assert_eq!(before.len(), " transcribe ".len());
    assert!(spots(&app, NoteKind::Translation).is_empty());

    // Moving the mouse onto it does nothing.
    app.dirty = false;
    mouse(&mut app, MouseEventKind::Moved, before[0]);
    assert!(!app.dirty);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(spots(&app, NoteKind::Transcript), before);
    assert!(spots(&app, NoteKind::Translation).is_empty());

    // Selecting the message adds the translate button to the left; the transcribe
    // button stays in the same place.
    select(&mut app, 1);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(spots(&app, NoteKind::Transcript), before);
    let other = spots(&app, NoteKind::Translation);
    assert!(!other.is_empty(), "the caption can be translated");
    assert!(
        other
            .iter()
            .all(|(column, row)| *row == before[0].1 && *column < before[0].0)
    );

    // The click does what the button under it said: nothing is translated.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), before[0]);
    assert_eq!(asked(&mut commands), ["FetchSpeech(run 1)"]);
    assert!(app.take_note_starts().is_empty());
    assert_eq!(note(&app, "$v1", NoteKind::Translation), None);
}

#[test]
fn a_message_with_a_read_marker_on_its_only_row_has_its_button_too() {
    let dir = Dir::new("notes-marker");
    let mut read = text("t", "Guten Morgen");
    read.read_by = crate::model::ReadBy {
        readers: vec![crate::model::Reader {
            name: "Carol".into(),
            time: String::new(),
            ..Default::default()
        }],
        total: 1,
    };
    let (mut app, _commands) = app_with(vec![read], &dir, true);
    app.read_markers = true;
    select(&mut app, 0);
    let shown = screen(&mut app, 100, 30);
    let row = shown
        .lines()
        .find(|line| line.contains("Guten Morgen"))
        .expect("the message's row");
    assert!(row.contains(" translate "), "{shown}");
    // The marker is still at the end of the row, after the button.
    let after = row.split(" translate ").nth(1).unwrap_or_default();
    assert!(after.contains('✓'), "{shown}");
}

#[test]
fn a_language_that_reads_as_an_option_is_refused_in_the_settings_and_the_config() {
    let (mut app, _commands) = bare_app(Vec::new());
    app.set_translate_language("--engine=other");
    assert_eq!(app.notes.translate_language, "en");
    assert!(toast(&app).contains("cannot start with"));
    let config = crate::config::Config {
        translate_language: "-x".into(),
        ..Default::default()
    };
    assert_eq!(
        NotesState::new(&config, &crate::probes::TestProbes::default()).translate_language,
        "en"
    );
}

#[tokio::test]
async fn a_key_press_runs_the_users_program_and_its_text_is_drawn_under_the_message() {
    let dir = Dir::new("notes-join");
    let (mut app, mut commands) = app_with(vec![text("t", "guten morgen")], &dir, true);
    // The user's translator: a shell script that shouts what it reads and says
    // where it was told to translate to, both ways.
    let script = dir.file(
        "shout.sh",
        "tr a-z A-Z\necho\necho \"to $1 and $MATRIX_RAT_TRANSLATE_TO\"\n",
        0o644,
    );
    app.set_translate_command(&format!("/bin/sh {} {{lang}}", script.display()));
    app.set_translate_language("fr");
    select(&mut app, 0);
    app.on_event(key(KeyCode::Char('L')));
    let mut starts = app.take_note_starts();
    assert_eq!(starts.len(), 1);
    assert!(screen(&mut app, 100, 30).contains("translating…"));

    // As the event loop does: the program runs as a task and its last word comes
    // back to the app.
    let (news, mut back) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(textcmd::run(starts.remove(0), news));
    let done = tokio::time::timeout(std::time::Duration::from_secs(30), back.recv())
        .await
        .expect("the program ends in time")
        .expect("the run answers");
    app.on_note_done(done);

    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("┊ translation: GUTEN MORGEN"), "{shown}");
    assert!(shown.contains("┊ to fr and fr"), "{shown}");
    assert!(!shown.contains("translating…"), "{shown}");
    assert!(app.notes.runs.is_empty());
    // Nothing went to the worker.
    assert!(commands.try_recv().is_err());
}
