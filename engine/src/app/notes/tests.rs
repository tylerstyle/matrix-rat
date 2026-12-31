//! What the tests of transcripts and translations share: an app with an account and a room, in
//! which programs are "found" but never started. The tests play the worker and the shell
//! ([`fetched`], [`wrote`]).

mod buttons;

use std::sync::Arc;

use matrix_sdk::ruma::events::room::MediaSource;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::Pane;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, SyncStatus};
use crate::model::{Attachment, AudioMeta, ItemRef, MediaKind, Message, Room, RoomKind};
use crate::notes::NoteState;
use crate::textcmd::tests::Dir;
use crate::textcmd::{Done, Output};

pub(super) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(super) fn voice(id: &str) -> Message {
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

pub(super) fn text(id: &str, body: &str) -> Message {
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
pub(super) fn app_with(
    messages: Vec<Message>,
    dir: &Dir,
    ffmpeg: bool,
) -> (App, UnboundedReceiver<MatrixCmd>) {
    let (mut app, commands) = bare_app(messages);
    app.set_test_notes(dir.0.as_path().to_owned(), ffmpeg);
    (app, commands)
}

/// The same with nothing set up.
pub(super) fn bare_app(messages: Vec<Message>) -> (App, UnboundedReceiver<MatrixCmd>) {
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
pub(super) fn asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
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

pub(super) fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(text, _)| text.as_str())
}

pub(super) fn select(app: &mut App, index: usize) {
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(index);
}

pub(super) fn note(app: &App, event: &str, kind: NoteKind) -> Option<NoteState> {
    app.notes().get(event, kind).map(|note| note.state.clone())
}

/// The worker's answer with the sound's file; the program's request, as the event
/// loop would take it (once it made the converted sound's file, as the shell does).
pub(super) fn fetched(app: &mut App, id: u64, dir: &Dir) -> textcmd::Request {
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

pub(super) fn wrote(app: &mut App, id: u64, text: &str) {
    app.on_note_done(Done {
        id,
        result: Ok(Output {
            text: text.to_owned(),
            truncated: false,
        }),
    });
}

pub(super) fn args(step: &textcmd::Step) -> Vec<String> {
    step.command
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

pub(super) fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    format!("{}", terminal.backend())
}
