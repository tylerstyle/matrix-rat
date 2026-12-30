use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::ruma::events::room::MediaSource;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::sound::AudioView;
use crate::action::{Action, Pane};
use crate::app::{App, OsRequest};
use crate::audio::{
    self, Control, End, Fetched, Formats, Kind, NoPlayer, PlaybackSpeed, PlayerEvent, PlayerUpdate,
    Reported, TempAudio,
};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, SyncStatus};
use crate::model::{Attachment, AudioMeta, ItemRef, MediaKind, Message, MsgKind, Room, RoomKind};

/// A fresh empty folder for one test, removed at its end.
pub(super) struct Dir(pub(super) PathBuf);

impl Dir {
    pub(super) fn new(name: &str) -> Self {
        // Short: a socket's path in it must fit a socket's address.
        let path = std::env::temp_dir().join(format!(
            "mr-{name}-{}",
            crate::time::SystemTime::now()
                .duration_since(crate::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000_000
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

/// A voice message `id`, twelve seconds long, with a waveform if `waveform`.
pub(super) fn voice(id: &str, waveform: bool) -> Message {
    let address = format!("mxc://example.org/{id}");
    let meta = AudioMeta {
        duration: Some(Duration::from_secs(12)),
        waveform: if waveform {
            vec![
                120, 340, 610, 900, 1024, 700, 450, 260, 520, 830, 990, 640, 300, 150, 380, 720,
                940, 560, 240, 100, 330, 680, 870, 410,
            ]
        } else {
            Vec::new()
        },
        mime: Some("audio/ogg".to_owned()),
    };
    let bars = if waveform {
        format!("\n{}", audio::bars(&meta.waveform))
    } else {
        String::new()
    };
    Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "alice".to_owned(),
        time: "10:00".to_owned(),
        day: "Today".to_owned(),
        body: format!("🎤 {id}.ogg · 0:12 · 2.0 kB{bars}"),
        file: Some(Attachment {
            key: address.clone(),
            name: format!("{id}.ogg"),
            size: Some(2000),
            kind: MediaKind::Voice,
            source: Box::new(MediaSource::Plain(address.as_str().into())),
            audio: Some(Arc::new(meta)),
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

/// An app with an account (a fake worker), room Alpha showing `messages` and an
/// empty room Beta, and an mpv that is never started.
pub(super) fn app_with(messages: Vec<Message>, dir: &Dir) -> (App, UnboundedReceiver<MatrixCmd>) {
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
    app.set_test_player(Kind::Mpv, dir.0.clone());
    (app, commands)
}

/// What was asked of the worker about sounds.
pub(super) fn asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if matches!(
            command,
            MatrixCmd::FetchAudio { .. } | MatrixCmd::CancelAudio
        ) {
            seen.push(command.describe());
        }
    }
    seen
}

pub(super) fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(text, _)| text.as_str())
}

/// The file arrives for sound `id`: the player is to be started. Its request, as
/// the event loop would take it.
pub(super) fn fetched(app: &mut App, id: u64, dir: &Dir) -> audio::Request {
    let file = TempAudio::create(&dir.0, Some("audio/ogg"), b"OggS").unwrap();
    app.on_matrix(MatrixEvent::AudioFetched {
        id,
        result: Ok(Fetched::File(file)),
    });
    app.take_audio_start().expect("a player to start")
}

pub(super) fn select(app: &mut App, index: usize) {
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(index);
}

pub(super) fn update(app: &mut App, id: u64, event: PlayerEvent) {
    app.on_audio(PlayerUpdate { id, event });
}

#[test]
fn x_plays_and_x_again_stops() {
    let dir = Dir::new("toggle");
    let (mut app, mut commands) = app_with(vec![text("t", "hi"), voice("v1", true)], &dir);
    select(&mut app, 1);
    assert!(app.audio_caps().can_play);
    app.on_event(key(KeyCode::Char('x')));
    assert_eq!(asked(&mut commands), ["FetchAudio(sound 1)"]);
    assert!(app.audio_loading());
    assert!(app.audio_caps().selected);
    let room = app.rooms[0].clone();
    assert_eq!(app.audio_in(&room), Some((1, AudioView::Loading)));

    let mut request = fetched(&mut app, 1, &dir);
    assert_eq!(request.id, 1);
    assert_eq!(request.player.kind(), Kind::Mpv);
    // mpv's control socket is named by the shell, which starts it.
    assert!(request.socket.is_none());
    assert!(!app.audio_loading());
    assert!(matches!(
        app.audio_in(&room),
        Some((1, AudioView::Playing { length: Some(length), paused: false, .. }))
            if length == Duration::from_secs(12)
    ));

    app.on_event(key(KeyCode::Char('x')));
    assert_eq!(request.control.try_recv(), Ok(Control::Stop));
    assert!(app.audio_in(&room).is_none());
    assert!(!app.audio_caps().active);
    // The player's last word about it changes nothing.
    update(&mut app, 1, PlayerEvent::Ended(End::Stopped));
    assert!(app.toast.is_none());
    assert!(asked(&mut commands).is_empty());
}

#[test]
fn a_thread_shows_its_first_message_playing() {
    let dir = Dir::new("thread-root");
    let (mut app, mut commands) = app_with(vec![text("t", "hi"), voice("v1", true)], &dir);
    select(&mut app, 1);
    app.on_event(key(KeyCode::Char('x')));
    fetched(&mut app, 1, &dir);
    // The thread shows the message as its first, under another id.
    app.open_thread(1);
    assert!(app.thread_open());
    let room = app.rooms[0].clone();
    assert_ne!(room.messages[0].id, "v1");
    assert!(matches!(
        app.audio_in(&room),
        Some((0, AudioView::Playing { .. }))
    ));
    // `x` on it stops it instead of starting it again.
    select(&mut app, 0);
    assert!(app.audio_caps().selected);
    app.on_event(key(KeyCode::Char('x')));
    assert!(!app.audio_caps().active);
    assert_eq!(asked(&mut commands), ["FetchAudio(sound 1)"]);

    // The other way round: started in the thread, shown in the room.
    app.on_event(key(KeyCode::Char('x')));
    fetched(&mut app, 2, &dir);
    app.close_thread();
    assert!(!app.thread_open());
    let room = app.rooms[0].clone();
    assert!(matches!(
        app.audio_in(&room),
        Some((1, AudioView::Playing { .. }))
    ));
}

#[test]
fn playing_another_stops_the_first() {
    let dir = Dir::new("another");
    let (mut app, mut commands) = app_with(vec![voice("v1", true), voice("v2", false)], &dir);
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    let mut first = fetched(&mut app, 1, &dir);
    select(&mut app, 1);
    app.perform(Action::PlayAudio);
    assert_eq!(first.control.try_recv(), Ok(Control::Stop));
    assert_eq!(
        asked(&mut commands),
        ["FetchAudio(sound 1)", "FetchAudio(sound 2)"]
    );
    // A download that is replaced is given up by the worker itself; a late answer
    // for the first is dropped, with its file.
    let late = TempAudio::create(&dir.0, None, b"x").unwrap();
    let late_path = late.path().to_owned();
    app.on_matrix(MatrixEvent::AudioFetched {
        id: 1,
        result: Ok(Fetched::File(late)),
    });
    assert!(app.take_audio_start().is_none());
    assert!(!late_path.exists());
    let room = app.rooms[0].clone();
    assert_eq!(app.audio_in(&room), Some((1, AudioView::Loading)));
    // And news of the first player is not about the second.
    update(&mut app, 1, PlayerEvent::Ended(End::Failed));
    assert!(app.toast.is_none());
    assert!(app.audio_loading());
}

#[test]
fn a_download_is_given_up_by_x_esc_and_a_late_answer_is_dropped() {
    let dir = Dir::new("cancel");
    let (mut app, mut commands) = app_with(vec![voice("v1", true)], &dir);
    select(&mut app, 0);
    app.on_event(key(KeyCode::Char('x')));
    app.on_event(key(KeyCode::Char('x')));
    assert_eq!(asked(&mut commands), ["FetchAudio(sound 1)", "CancelAudio"]);
    let late = TempAudio::create(&dir.0, None, b"x").unwrap();
    let path = late.path().to_owned();
    app.on_matrix(MatrixEvent::AudioFetched {
        id: 1,
        result: Ok(Fetched::File(late)),
    });
    assert!(app.take_audio_start().is_none());
    assert!(!path.exists(), "the file of a sound not wanted is removed");

    // Esc: the download is the first thing it steps back from; the message stays
    // selected.
    app.on_event(key(KeyCode::Char('x')));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(asked(&mut commands), ["FetchAudio(sound 2)", "CancelAudio"]);
    assert_eq!(app.timeline.selected, Some(0));
    assert!(!app.audio_caps().active);

    // A download that fails says why, in our words.
    app.on_event(key(KeyCode::Char('x')));
    app.on_matrix(MatrixEvent::AudioFetched {
        id: 3,
        result: Err("the download failed".to_owned()),
    });
    assert_eq!(toast(&app), "Could not play it: the download failed");
    assert!(!app.audio_caps().active);
}

#[test]
fn the_end_is_the_players_and_a_failure_is_said_in_our_words() {
    let dir = Dir::new("end");
    let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    fetched(&mut app, 1, &dir);
    update(&mut app, 1, PlayerEvent::Ended(End::Finished));
    assert!(!app.audio_caps().active);
    assert!(app.toast.is_none());

    app.perform(Action::PlayAudio);
    fetched(&mut app, 2, &dir);
    update(&mut app, 2, PlayerEvent::Ended(End::Failed));
    assert!(!app.audio_caps().active);
    assert_eq!(toast(&app), "The player could not play this file");
}

#[test]
fn leaving_the_room_or_closing_the_chat_stops_it_and_scrolling_does_not() {
    let dir = Dir::new("rooms");
    let (mut app, mut commands) = app_with(vec![voice("v1", true), text("t", "hi")], &dir);
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    let mut request = fetched(&mut app, 1, &dir);
    // Selecting another message, scrolling, a popup, the tick: it goes on.
    select(&mut app, 1);
    app.perform(Action::PageUp);
    app.perform(Action::ToggleHelp);
    app.perform(Action::ToggleHelp);
    app.on_tick();
    assert!(request.control.try_recv().is_err());
    assert!(app.audio_caps().active);
    // `x` on a message that is not voice or audio stops it.
    app.on_event(key(KeyCode::Char('x')));
    assert_eq!(request.control.try_recv(), Ok(Control::Stop));

    // Another room.
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    let mut request = fetched(&mut app, 2, &dir);
    app.perform(Action::OpenRoom(1));
    assert_eq!(request.control.try_recv(), Ok(Control::Stop));
    assert!(!app.audio_caps().active);

    // The chat closed while it loads: the download is given up.
    app.perform(Action::OpenRoom(0));
    select(&mut app, 0);
    asked(&mut commands);
    app.perform(Action::PlayAudio);
    app.close_chat();
    assert_eq!(asked(&mut commands), ["FetchAudio(sound 3)", "CancelAudio"]);

    // The room gone from the list (left, here or elsewhere): stopped on the tick.
    app.perform(Action::OpenRoom(0));
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    let mut request = fetched(&mut app, 4, &dir);
    app.rooms.remove(0);
    app.active = 0;
    app.on_tick();
    assert_eq!(request.control.try_recv(), Ok(Control::Stop));
    assert!(!app.audio_caps().active);
}

#[test]
fn quitting_logging_out_and_suspending_stop_it() {
    let dir = Dir::new("quit");
    let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
    for stop in [Action::Suspend, Action::Quit] {
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        let id = app.audio.next_id;
        let mut request = fetched(&mut app, id, &dir);
        app.perform(stop);
        // Quitting: the event loop stops it on the way out; the app going away
        // closes the channel, which stops it too.
        if stop == Action::Quit {
            assert!(app.should_quit);
            app.stop_audio();
        }
        assert_eq!(request.control.try_recv(), Ok(Control::Stop), "{stop:?}");
    }
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    let id = app.audio.next_id;
    let request = fetched(&mut app, id, &dir);
    app.reset_session();
    assert!(!app.audio_caps().active);
    // Nor is anything left of one that had ended by itself.
    app.audio.shown = Some((3, true));
    app.reset_session();
    assert_eq!(app.audio.shown, None);
    drop(app);
    let mut control = request.control;
    assert!(matches!(control.try_recv(), Ok(Control::Stop) | Err(_)));
}

#[test]
fn suspending_from_the_picture_viewer_stops_it_too() {
    let dir = Dir::new("viewer");
    let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    let id = app.audio.next_id;
    let mut request = fetched(&mut app, id, &dir);
    // The viewer handles its keys itself.
    app.on_viewer_key(
        crate::input::KeyCode::Char('z'),
        crate::input::KeyModifiers::CONTROL,
    );
    assert!(app.suspend_requested);
    assert_eq!(request.control.try_recv(), Ok(Control::Stop));
}

#[test]
fn pause_and_seek_on_the_message_that_plays_with_mpv() {
    let dir = Dir::new("pause");
    let (mut app, _commands) = app_with(vec![voice("v1", true), text("t", "hi")], &dir);
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    let mut request = fetched(&mut app, 1, &dir);
    // Before mpv answers on its socket nothing is sent, and nothing said.
    app.on_event(key(KeyCode::Char(' ')));
    assert!(request.control.try_recv().is_err());
    assert!(app.toast.is_none());
    update(&mut app, 1, PlayerEvent::Controllable);
    assert!(app.audio_caps().can_pause);
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Right));
    let sent: Vec<Control> = std::iter::from_fn(|| request.control.try_recv().ok()).collect();
    assert_eq!(
        sent,
        [Control::TogglePause, Control::Seek(-5), Control::Seek(5)]
    );
    // What mpv says is what is shown.
    update(
        &mut app,
        1,
        PlayerEvent::State(Reported {
            position: Some(Duration::from_secs(5)),
            paused: true,
            length: Some(Duration::from_secs(13)),
        }),
    );
    assert!(app.audio_caps().paused);
    let room = app.rooms[0].clone();
    assert_eq!(
        app.audio_in(&room),
        Some((
            0,
            AudioView::Playing {
                position: Duration::from_secs(5),
                length: Some(Duration::from_secs(13)),
                paused: true
            }
        ))
    );
    // On another message these keys do nothing, as before.
    select(&mut app, 1);
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Left));
    assert!(request.control.try_recv().is_err());
    assert!(!app.audio_caps().can_pause);
}

#[test]
fn other_players_have_no_pause_and_a_clock_for_the_position() {
    let dir = Dir::new("clock");
    let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
    app.set_test_player(Kind::PwPlay, dir.0.clone());
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    let mut request = fetched(&mut app, 1, &dir);
    assert!(request.socket.is_none());
    app.on_event(key(KeyCode::Char(' ')));
    assert!(request.control.try_recv().is_err());
    assert_eq!(toast(&app), "Pause and seek need mpv as the audio player");
    assert!(!app.audio_caps().can_pause);
    let room = app.rooms[0].clone();
    let Some((
        0,
        AudioView::Playing {
            position,
            length,
            paused: false,
        },
    )) = app.audio_in(&room)
    else {
        panic!("not playing");
    };
    assert!(position < Duration::from_secs(5));
    assert_eq!(length, Some(Duration::from_secs(12)));
}

#[test]
fn what_cannot_be_played_here_is_not_offered_and_says_why() {
    let dir = Dir::new("refusals");
    let large = || {
        let mut message = voice("big", false);
        message.file.as_mut().unwrap().size = Some(audio::MAX_FILE + 1);
        message
    };
    let (mut app, mut commands) = app_with(vec![voice("v1", true), large()], &dir);
    let menu_labels = |app: &mut App| -> Vec<String> {
        app.perform(Action::ContextMenu);
        let labels = match &app.modal {
            Some(crate::modal::Modal::Menu(menu)) => {
                menu.items.iter().map(|item| item.label.clone()).collect()
            }
            _ => Vec::new(),
        };
        app.modal = None;
        labels
    };
    select(&mut app, 0);
    let labels = menu_labels(&mut app);
    assert!(labels.contains(&"Play audio".to_owned()), "{labels:?}");
    assert!(
        labels.contains(&"Play in system player".to_owned()),
        "{labels:?}"
    );

    // Over SSH.
    app.audio.ssh = true;
    select(&mut app, 0);
    assert!(!app.audio_caps().can_play);
    let labels = menu_labels(&mut app);
    assert!(
        !labels.contains(&"Play in system player".to_owned()),
        "{labels:?}"
    );
    assert_eq!(
        labels.iter().filter(|l| l.as_str() == "Play audio").count(),
        1
    );
    app.perform(Action::PlayAudio);
    assert_eq!(
        toast(&app),
        "Audio plays on the machine matrix-rat runs on: s saves the file instead"
    );
    app.audio.ssh = false;

    // No player.
    app.audio.player = Err(NoPlayer::NoneFound);
    assert!(!app.audio_caps().can_play);
    app.perform(Action::PlayAudio);
    assert_eq!(
        toast(&app),
        "No audio player found (mpv, ffplay, pw-play, paplay or aplay)"
    );
    app.set_test_player(Kind::Mpv, dir.0.clone());

    // Too large.
    select(&mut app, 1);
    app.perform(Action::PlayAudio);
    assert!(
        toast(&app).starts_with("big.ogg is 101 MB, too large to play here"),
        "{}",
        toast(&app)
    );
    assert!(asked(&mut commands).is_empty());

    // The demo has no account.
    app.matrix = None;
    select(&mut app, 0);
    assert!(!app.audio_caps().can_play);
    app.perform(Action::PlayAudio);
    assert_eq!(toast(&app), "The demo has no account to play audio with");

    // Nothing of the kind selected, nothing playing.
    app.timeline.selected = None;
    app.perform(Action::PlayAudio);
    assert_eq!(toast(&app), "Select a voice or audio message to play it");
    assert!(asked(&mut commands).is_empty());
}

#[test]
fn a_click_on_the_mark_plays_and_stops() {
    let dir = Dir::new("click");
    let (mut app, mut commands) = app_with(vec![voice("v1", true)], &dir);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let screen = format!("{}", terminal.backend());
    let row = screen
        .lines()
        .position(|line| line.contains("▶ 🎤"))
        .unwrap() as u16;
    let buffer = terminal.backend().buffer();
    let column = (0..buffer.area.width)
        .find(|x| buffer[(*x, row)].symbol() == "▶")
        .unwrap();
    let click = InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
    app.on_event(click.clone());
    assert_eq!(asked(&mut commands), ["FetchAudio(sound 1)"]);
    assert_eq!(app.timeline.selected, Some(0));
    let mut request = fetched(&mut app, 1, &dir);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let shown = format!("{}", terminal.backend());
    // The time since the player started; a slow machine may be past the first second.
    assert!(
        shown.contains("■ 0:0") && shown.contains("/ 0:12 1× · 🎤 v1.ogg"),
        "{shown}"
    );
    app.on_event(click);
    assert_eq!(request.control.try_recv(), Ok(Control::Stop));
}

/// Room Alpha with a voice message with a waveform, one without, and text; the first
/// playing at 0:05 (as mpv says) and selected.
fn playing_app(dir: &Dir) -> App {
    let (mut app, _commands) = app_with(
        vec![
            text("t1", "listen to this"),
            voice("waves", true),
            voice("plain", false),
            text("t2", "and this one has no waveform"),
        ],
        dir,
    );
    select(&mut app, 1);
    app.perform(Action::PlayAudio);
    // The request is dropped: nothing plays in a test.
    fetched(&mut app, 1, dir);
    update(&mut app, 1, PlayerEvent::Controllable);
    update(
        &mut app,
        1,
        PlayerEvent::State(Reported {
            position: Some(Duration::from_millis(5_400)),
            paused: false,
            length: None,
        }),
    );
    app
}

/// The palette pauses the message that was selected when it opened. While it was open, the
/// message can have gone.
#[test]
fn the_palette_says_when_the_message_to_pause_is_gone() {
    let dir = Dir::new("palette-pause");
    let mut app = playing_app(&dir);
    for gone in [false, true] {
        app.toast = None;
        app.perform(Action::OpenPalette);
        for letter in "pause audio".chars() {
            app.on_event(key(KeyCode::Char(letter)));
        }
        if gone {
            app.rooms[0].messages.truncate(1);
        }
        app.after_a_pause();
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        let said = app.toast.as_ref().map(|(text, _)| text.as_str());
        assert_eq!(said, gone.then_some("That message is no longer available"));
    }
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    format!("{}", terminal.backend())
}

#[test]
fn a_playing_voice_message_100x30() {
    let dir = Dir::new("snap-wide");
    let mut app = playing_app(&dir);
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("■ 0:05 / 0:12 1× · 🎤 waves.ogg"), "{shown}");
    assert!(shown.contains("▶ 🎤 plain.ogg · 0:12 · 2.0 kB"), "{shown}");
    // The hints: stop, pause and the arrows.
    assert!(shown.contains("x stop"), "{shown}");
    assert!(shown.contains("Space pause"), "{shown}");
    assert!(shown.contains("←→ seek"), "{shown}");
    insta::assert_snapshot!(shown);
}

#[test]
fn a_playing_voice_message_80x24() {
    let dir = Dir::new("snap-narrow");
    let mut app = playing_app(&dir);
    // The one without a waveform plays: its bar is in its first row.
    select(&mut app, 2);
    app.perform(Action::PlayAudio);
    fetched(&mut app, 2, &dir);
    update(&mut app, 2, PlayerEvent::Controllable);
    update(
        &mut app,
        2,
        PlayerEvent::State(Reported {
            position: Some(Duration::from_secs(3)),
            paused: true,
            length: None,
        }),
    );
    let shown = screen(&mut app, 80, 24);
    // The second of alice's messages in a row: drawn over, its dot stays.
    assert!(
        shown.contains("· ■ 0:03 / 0:12 1× paused ━━━━━━──"),
        "{shown}"
    );
    assert!(shown.contains("Space resume"), "{shown}");
    insta::assert_snapshot!(shown);
}

#[test]
fn the_hint_offers_play_and_the_palette_stop() {
    let dir = Dir::new("hints");
    let (mut app, _commands) = app_with(vec![voice("v1", true), text("t", "hi")], &dir);
    select(&mut app, 0);
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("x play"), "{shown}");
    // Over SSH, the open key (`v`, then `o`) plays it in the system's player as
    // before.
    app.audio.ssh = true;
    let shown = screen(&mut app, 100, 30);
    assert!(
        !shown.contains("x play") && shown.contains("v play"),
        "{shown}"
    );
    app.audio.ssh = false;

    app.perform(Action::PlayAudio);
    fetched(&mut app, 1, &dir);
    select(&mut app, 1);
    let context = app.palette_context();
    assert!(context.audio.active && !context.audio.can_play);
    let palette = crate::palette::Palette::open(context);
    let titles: Vec<&str> = palette
        .entries
        .iter()
        .filter(|entry| entry.target == crate::palette::Target::Action(Action::PlayAudio))
        .map(|entry| entry.title.as_str())
        .collect();
    assert_eq!(titles, ["Stop audio"]);
}

#[test]
fn a_read_marker_stays_where_it_is_while_it_plays() {
    let dir = Dir::new("marker");
    let mut message = voice("v1", true);
    message.read_by = crate::model::ReadBy {
        readers: vec![crate::model::Reader {
            name: "Bob".to_owned(),
            time: "10:05".to_owned(),
            ..Default::default()
        }],
        total: 1,
    };
    let bars = audio::bars(
        &message
            .file
            .as_ref()
            .unwrap()
            .audio
            .as_ref()
            .unwrap()
            .waveform,
    );
    let (mut app, _commands) = app_with(vec![message], &dir);
    let marked = |shown: &str| {
        shown
            .lines()
            .find(|line| line.contains("✓ Bob"))
            .unwrap_or_else(|| panic!("no marker:\n{shown}"))
            .to_owned()
    };
    let idle = marked(&screen(&mut app, 100, 30));
    assert!(idle.contains(&bars), "{idle}");
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    fetched(&mut app, 1, &dir);
    update(&mut app, 1, PlayerEvent::Controllable);
    update(
        &mut app,
        1,
        PlayerEvent::State(Reported {
            position: Some(Duration::from_secs(6)),
            ..Reported::default()
        }),
    );
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("■ 0:06 / 0:12"), "{shown}");
    // The waveform's row, drawn as it plays, with the marker where it was.
    let playing = marked(&shown);
    assert!(playing.contains(&bars), "{playing}");
    assert_eq!(playing.find("✓ Bob"), idle.find("✓ Bob"));
}

#[test]
fn the_setting_names_a_command_of_the_users() {
    let dir = Dir::new("setting");
    let (mut app, _commands) = app_with(Vec::new(), &dir);
    let player = dir.0.join("my-player");
    std::fs::write(&player, "").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&player, std::fs::Permissions::from_mode(0o755)).unwrap();
    app.set_audio_player(&format!("{} --quiet", player.display()));
    assert_eq!(
        app.audio.setting_text(),
        format!("{} --quiet", player.display())
    );
    assert_eq!(toast(&app), "Voice and audio play with my-player");
    app.set_audio_player("no-such-player-anywhere-really");
    assert_eq!(
        app.audio.setting_text(),
        "no-such-player-anywhere-really (not found)"
    );
    assert_eq!(
        toast(&app),
        "The audio player named in the settings was not found"
    );
    app.set_audio_player("  ");
    assert_eq!(app.audio.setting, "auto");
}

/// As [`app_with`], in the browser: nothing to run there and no folder, the page
/// plays what `formats` names (as the web shell sets it up).
pub(super) fn browser_with(
    messages: Vec<Message>,
    formats: Formats,
) -> (App, UnboundedReceiver<MatrixCmd>) {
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
    app.set_platform(crate::platform::Platform::Browser);
    app.set_audio_formats(formats);
    (app, commands)
}

/// What was asked of the page about sounds.
pub(super) fn page_asked(app: &mut App) -> Vec<OsRequest> {
    app.take_os_requests()
        .into_iter()
        .filter(|request| {
            matches!(
                request,
                OsRequest::UnlockAudio { .. }
                    | OsRequest::ReleaseAudio
                    | OsRequest::PlayAudio { .. }
                    | OsRequest::AudioControl { .. }
            )
        })
        .collect()
}

/// The start of an Ogg/Opus file, as Element's voice messages are.
pub(super) fn opus() -> Vec<u8> {
    let mut bytes = b"OggS\0\x02".to_vec();
    bytes.resize(28, 0);
    bytes.extend_from_slice(b"OpusHead\x01\x01");
    bytes
}

pub(super) fn bytes_arrive(app: &mut App, id: u64, bytes: Vec<u8>) {
    app.on_matrix(MatrixEvent::AudioFetched {
        id,
        result: Ok(Fetched::Bytes(bytes)),
    });
}

pub(super) fn stop(id: u64) -> OsRequest {
    OsRequest::AudioControl {
        id,
        control: Control::Stop,
    }
}

pub(super) fn unlock(voice: bool) -> OsRequest {
    OsRequest::UnlockAudio { voice }
}

#[test]
fn deleting_the_message_stops_its_sound() {
    let dir = Dir::new("deleted");
    let (mut app, _commands) = app_with(vec![voice("v1", true), text("t", "hi")], &dir);
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    let mut request = fetched(&mut app, 1, &dir);
    app.on_tick();
    assert!(request.control.try_recv().is_err());
    // Deleted, here or elsewhere: its file is gone with it.
    let delete = |app: &mut App| {
        let message = &mut app.rooms[0].messages[0];
        message.kind = MsgKind::Redacted;
        message.file = None;
    };
    delete(&mut app);
    app.on_tick();
    assert_eq!(request.control.try_recv(), Ok(Control::Stop));
    assert!(!app.audio_caps().active);

    // In the browser the page is told.
    let (mut app, _commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
    select(&mut app, 0);
    app.perform(Action::PlayAudio);
    bytes_arrive(&mut app, 1, opus());
    page_asked(&mut app);
    app.on_tick();
    assert!(page_asked(&mut app).is_empty());
    delete(&mut app);
    app.on_tick();
    assert_eq!(page_asked(&mut app), [stop(1)]);
}

#[test]
fn what_is_asked_of_the_page_prints_no_bytes() {
    let shown = format!(
        "{:?}",
        OsRequest::PlayAudio {
            id: 4,
            bytes: b"secret sound".to_vec(),
            mime: "audio/ogg",
            voice: true,
            speed: PlaybackSpeed::X1_5,
        }
    );
    assert_eq!(
        shown,
        "PlayAudio { id: 4, bytes_len: 12, mime: \"audio/ogg\", voice: true, speed: X1_5 }"
    );
    assert_eq!(format!("{:?}", unlock(true)), "UnlockAudio { voice: true }");
    assert_eq!(format!("{:?}", OsRequest::ReleaseAudio), "ReleaseAudio");
    assert_eq!(
        format!("{:?}", stop(4)),
        "AudioControl { id: 4, control: Stop }"
    );
    assert_eq!(
        format!("{:?}", Fetched::Bytes(b"secret".to_vec())),
        "Fetched::Bytes(6 bytes)"
    );
}

#[test]
fn debug_output_names_no_room_message_file_or_folder() {
    let dir = Dir::new("debug");
    let mut app = playing_app(&dir);
    app.audio.setting = "/home/alice/bin/secret-player".to_owned();
    let shown = format!("{app:?}");
    assert!(shown.contains("AudioState"), "{shown}");
    for private in [
        "!alpha",
        "waves",
        "mxc://",
        "secret-player",
        "matrix-rat-playback",
    ] {
        assert!(!shown.contains(private), "{private} in {shown}");
    }
}
