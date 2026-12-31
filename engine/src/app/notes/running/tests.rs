//! Notes in the making: the steps up to the text, stopping them, what fails, and how many run at
//! once.

use super::*;
use crate::action::{Action, Pane};
use crate::app::notes::tests::{
    app_with, args, asked, fetched, key, note, screen, select, text, toast, voice, wrote,
};
use crate::input::KeyCode;
use crate::matrix::MatrixEvent;
use crate::textcmd::tests::Dir;
use crate::textcmd::{Done, Failure, Output};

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
