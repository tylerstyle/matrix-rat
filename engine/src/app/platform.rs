//! How the app differs in the browser ([`Platform::Browser`]) from the terminal
//! ([`Platform::Terminal`]): these are the tests for it. Most of them look at both, so that what
//! one of the two hides, words differently or offers alone stays in the other as it was.
//!
//! Here is what they share. [`rich_app`] has everything that can be had (a player, a recorder, a
//! program for transcripts, one for translations, one for summaries): what is missing there in the
//! browser is left out on purpose. The one test here is about what the page answers when it could
//! not open a link or copy a text.
//!
//! | File | Holds |
//! |---|---|
//! | `platform/left_out.rs` | actions, buttons and hints that the browser does not have |
//! | `platform/media.rs` | what plays in the page, and pictures |
//! | `platform/settings.rs` | the settings of one of the two alone, or in other words |
//! | `platform/keys.rs` | which keys the browser keeps for itself |
//! | `platform/logging_in.rs` | a login by the browser, one that is to be done again, a start that failed |
//! | `platform/notifications.rs` | whether the browser allows notifications |

mod keys;
mod left_out;
mod logging_in;
mod media;
mod notifications;
mod settings;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::ruma::events::room::MediaSource;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::App;
use crate::audio;
use crate::audio::recorder::Tool;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::matrix::{MatrixHandle, SyncStatus};
use crate::modal::{Modal, Setting};
use crate::model::{
    Attachment, AudioMeta, ImageInfo, ImageSource, ItemRef, MediaKind, MediaRef, Message, MsgKind,
    Room, RoomKind, SendState,
};
use crate::notes::{NoteKind, NoteState};
use crate::platform::{Apps, Platform};
use crate::ui;

fn render(app: &mut App, width: u16, height: u16) -> (Terminal<TestBackend>, String) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    let text = format!("{}", terminal.backend());
    (terminal, text)
}

fn click(app: &mut App, col: u16, row: u16) {
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }));
}

fn key(app: &mut App, code: KeyCode) {
    app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

/// The settings that only one of the two apps has.
fn of_only(apps: Apps) -> Vec<Setting> {
    let all = Setting::ALL.into_iter();
    let found: Vec<_> = all.filter(|setting| setting.apps() == apps).collect();
    assert!(!found.is_empty(), "{apps:?}");
    found
}

fn voice_message(id: &str) -> Message {
    let key = format!("mxc://example.org/{id}");
    let source = MediaSource::Plain(key.clone().into());
    Message {
        id: id.into(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "alice".into(),
        sender_id: Some("@alice:example.org".into()),
        time: "10:00".into(),
        day: "Today".into(),
        body: "▶ Voice message · 0:12".into(),
        state: SendState::Sent,
        file: Some(Attachment {
            key,
            name: "voice.ogg".into(),
            kind: MediaKind::Voice,
            size: Some(12_000),
            source: Box::new(source),
            audio: Some(Arc::new(AudioMeta {
                duration: Some(Duration::from_secs(12)),
                waveform: Vec::new(),
                mime: Some("audio/ogg".into()),
            })),
            mime: None,
            gif_loop: false,
        }),
        ..Message::default()
    }
}

fn picture_message(id: &str) -> Message {
    let key = format!("mxc://example.org/{id}");
    let source = MediaSource::Plain(key.clone().into());
    Message {
        id: id.into(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "alice".into(),
        sender_id: Some("@alice:example.org".into()),
        time: "10:01".into(),
        day: "Today".into(),
        body: "🖼 cat.png".into(),
        state: SendState::Sent,
        image: Some(ImageInfo {
            key,
            name: "cat.png".into(),
            caption: None,
            dimensions: Some((100, 100)),
            size: Some(2048),
            mime: None,
            sticker: false,
            blurhash: None,
            animated: None,
            source: ImageSource::Matrix(Box::new(MediaRef {
                full: source,
                thumbnail: None,
            })),
        }),
        ..Message::default()
    }
}

fn text_message(id: &str, body: &str) -> Message {
    Message {
        id: id.into(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "alice".into(),
        sender_id: Some("@alice:example.org".into()),
        time: "10:02".into(),
        day: "Today".into(),
        body: body.into(),
        state: SendState::Sent,
        kind: MsgKind::Text,
        ..Message::default()
    }
}

/// Connected app with every optional terminal capability enabled (player, recorder,
/// transcriber, translator, summary command) so every hidden action would otherwise
/// be offered in menus, palette, help and key list.
fn rich_app(platform: Platform) -> App {
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.sync = Some(SyncStatus::Synced);
    app.user_id = Some("@you:example.org".into());

    let mut room = Room::new("!room:example.org", "general", RoomKind::Room);
    room.unread = 3;
    room.messages = vec![
        voice_message("v1"),
        picture_message("p1"),
        text_message("t1", "Guten Morgen"),
    ];
    app.rooms = vec![room];
    app.active = 0;

    app.set_test_player(audio::Kind::Mpv, PathBuf::from("/nonexistent"));
    app.set_test_recorder(
        Tool::new(PathBuf::from("/bin/true"), Vec::new()),
        Tool::new(PathBuf::from("/bin/true"), Vec::new()),
    );
    app.set_test_notes(PathBuf::from("/nonexistent"), true);
    app.collect.command = Ok(crate::catchup::Command::for_test(
        PathBuf::from("/bin/true"),
        Vec::new(),
    ));
    // Give both voice and text messages finished notes so TranscribeAgain and
    // TranslateAgain appear on Terminal.
    app.notes.notes.set_from(
        "$v1",
        NoteKind::Transcript,
        NoteState::Done("hello".into()),
        0,
    );
    app.notes.notes.set_from(
        "$t1",
        NoteKind::Translation,
        NoteState::Done("Good morning".into()),
        0,
    );

    app.set_platform(platform);
    if platform.is_browser() {
        // As the web shell does at its start: its page plays every kind.
        app.set_audio_formats(audio::Formats::ALL);
        app.set_video_formats(crate::video::Formats::ALL);
    }
    app
}

fn toast(app: &App) -> Option<&str> {
    app.toast.as_ref().map(|(text, _)| text.as_str())
}

#[test]
fn a_refused_link_and_a_failed_copy_are_said() {
    let mut app = rich_app(Platform::Browser);
    let _ = app.take_dirty();
    app.on_open_refused();
    assert_eq!(toast(&app), Some("This link cannot be opened here"));
    assert!(
        app.take_dirty(),
        "the shell's answer comes outside any event"
    );
    app.on_copy_failed();
    assert_eq!(toast(&app), Some("Could not copy"));
    assert!(app.take_dirty());

    // A copy that came to nothing does not stay said in the popup that asked.
    app.open_user_info("@bob:example.org".into(), None, None);
    let Some(Modal::UserInfo(popup)) = &mut app.modal else {
        panic!("the user's popup did not open");
    };
    popup.notice = Some("Copied Matrix ID".to_owned());
    app.on_copy_failed();
    let Some(Modal::UserInfo(popup)) = &app.modal else {
        panic!("the user's popup closed");
    };
    assert_eq!(popup.notice, None);
    assert_eq!(toast(&app), Some("Could not copy"));
}
