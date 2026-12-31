//! What the tests of the saved messages share: an app with an account, a room of three messages and
//! a clock that stands still ([`connected`]). The tests answer in the worker's place.
//!
//! The tests here are those of the file: whose list it holds, and what happens to one that cannot
//! be read.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::{Action, Pane};
use crate::config::Config;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, SavedCmd, SavedEvent};
use crate::modal::Modal;
use crate::model::{ItemRef, Message, Room, RoomKind};
use crate::notify::NotifyMode;
use crate::saved::tests::friday;
use crate::saved::{Clock, RemindForm, SavedDetails, SavedItem, SavedPopup, SavedText, Stage};
use crate::ui;

pub(super) const ROOM: &str = "!garden:example.org";

pub(super) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(super) fn click(col: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

pub(super) fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

pub(super) fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    format!("{}", terminal.backend())
}

pub(super) fn find(text: &str, needle: &str) -> (u16, u16) {
    for (row, line) in text.lines().enumerate() {
        if let Some(byte) = line.find(needle) {
            // The backend prints a quote before each row.
            let col = crate::text::width(&line[..byte]).saturating_sub(1);
            return (col as u16, row as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{text}");
}

pub(super) fn toast(app: &App) -> &str {
    app.toast
        .as_ref()
        .map(|(text, _)| text.as_str())
        .unwrap_or("")
}

pub(super) fn message(n: usize, sender: &str, body: &str) -> Message {
    Message {
        id: format!("m{n}"),
        item: Some(ItemRef::Event(format!("$e{n}"))),
        sender: sender.to_owned(),
        sender_id: Some(format!("@{}:example.org", sender.to_lowercase())),
        body: body.to_owned(),
        ..Message::default()
    }
}

/// Logged in through a fake worker, with one room of three messages open, on an
/// 80x24 screen; the clock stands at Friday 14:30.
pub(super) fn connected() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (handle, commands) = MatrixHandle::for_test();
    let config = Config::default();
    let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.bookmarks.clock = Clock::Fixed(friday());
    let mut room = Room::new(ROOM, "Garden", RoomKind::Room);
    room.messages = vec![
        message(0, "Ann", "water the tomatoes"),
        message(1, "Bob", "the shed key is under the pot"),
        message(2, "Ann", "see you on Sunday"),
    ];
    app.rooms = vec![
        room,
        Room::new("!other:example.org", "Other", RoomKind::Room),
    ];
    app.active = 0;
    app.rooms_received = true;
    app.notify_mode = NotifyMode::Desktop;
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(1);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    screen(&mut app, &mut terminal);
    (app, terminal, commands)
}

pub(super) fn fetches(
    commands: &mut UnboundedReceiver<MatrixCmd>,
) -> Vec<(u64, Vec<(String, String)>)> {
    let mut out = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::Saved(SavedCmd::Fetch { request, items }) = command {
            out.push((request, items));
        }
    }
    out
}

pub(super) fn text_of(event: &str, sender: &str, snippet: &str) -> SavedDetails {
    SavedDetails {
        room_id: ROOM.into(),
        event_id: event.into(),
        sender: sender.into(),
        sender_id: Some(format!("@{}:example.org", sender.to_lowercase())),
        snippet: snippet.into(),
        text: SavedText::Text,
    }
}

pub(super) fn answer(app: &mut App, request: u64, items: Vec<SavedDetails>) {
    app.on_matrix(MatrixEvent::Saved(SavedEvent::Details { request, items }));
}

pub(super) fn popup(app: &App) -> &SavedPopup {
    match &app.modal {
        Some(Modal::Saved(popup)) => popup,
        other => panic!("no saved popup: {other:?}"),
    }
}

pub(super) fn form(app: &App) -> &RemindForm {
    match &popup(app).stage {
        Stage::Remind(form) => form,
        Stage::List => panic!("the list, not the form"),
    }
}

/// Moves the clock on by `secs`.
pub(super) fn later(app: &mut App, secs: i64) {
    app.bookmarks.clock = Clock::Fixed(friday() + jiff::SignedDuration::from_secs(secs));
}

pub(super) fn saved_ids(app: &App) -> Vec<&str> {
    app.bookmarks
        .store
        .items()
        .iter()
        .map(|item| item.event_id.as_str())
        .collect()
}

/// The selected message saved, with a reminder in an hour.
pub(super) fn with_reminder() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (mut app, terminal, mut commands) = connected();
    app.perform(Action::SaveForLater);
    app.bookmarks
        .store
        .set_reminder(ROOM, "$e1", Some(friday().timestamp().as_second() + 3600));
    app.toast = None;
    while commands.try_recv().is_ok() {}
    (app, terminal, commands)
}

pub(super) fn save_with_reminder(app: &mut App, event: &str, room: &str, after: i64) {
    app.bookmarks
        .store
        .add(SavedItem {
            room_id: room.into(),
            event_id: event.into(),
            thread: None,
            saved_at: 1,
            remind_at: Some(friday().timestamp().as_second() + after),
            done: false,
        })
        .unwrap();
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-app-saved-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const ME: &str = "@me:example.org";

#[test]
fn reminders_missed_while_the_app_was_away_are_due_at_the_next_start_without_a_notification() {
    let dir = scratch("missed");
    let file = dir.join("saved.json");
    {
        let (mut app, _terminal, _commands) = connected();
        app.set_saved_file(&file);
        app.load_saved(ME);
        app.perform(Action::RemindMe);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(saved_ids(&app), ["$e1"]);
    }
    let (mut app, mut terminal, mut commands) = connected();
    later(&mut app, 86_400);
    app.set_saved_file(&file);
    app.load_saved(ME);
    assert!(toast(&app).contains("came due while"), "{}", toast(&app));
    app.sync_saved_flags(ROOM);
    assert!(app.rooms[0].messages[1].saved);
    app.saved_tick(TEXT_WAIT);
    assert!(app.bookmarks.notices.is_empty());
    assert!(fetches(&mut commands).is_empty());
    app.toast = None;
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("1 reminder due"), "{text}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_damaged_file_does_not_stop_the_app_and_is_told() {
    let dir = scratch("damaged");
    let file = dir.join("saved.json");
    std::fs::write(&file, "{{{").unwrap();
    let (mut app, _terminal, _commands) = connected();
    app.set_saved_file(&file);
    app.load_saved(ME);
    assert!(toast(&app).contains("damaged"), "{}", toast(&app));
    app.perform(Action::SaveForLater);
    assert_eq!(saved_ids(&app), ["$e1"]);
    assert!(file.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_list_is_read_once_the_session_is_up_and_goes_from_memory_when_it_ends() {
    let dir = scratch("session");
    let file = dir.join("saved.json");
    {
        let (mut app, _terminal, _commands) = connected();
        app.set_saved_file(&file);
        app.load_saved(ME);
        app.perform(Action::RemindMe);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(saved_ids(&app), ["$e1"]);
    }
    // The next start, a day on. Before the session is up nobody knows whose list
    // the file holds: nothing is shown, nothing is due.
    let (handle, _commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
    app.bookmarks.clock = Clock::Fixed(friday() + jiff::SignedDuration::from_hours(24));
    app.notify_mode = NotifyMode::Desktop;
    app.set_saved_file(&file);
    app.saved_tick(TEXT_WAIT);
    assert!(saved_ids(&app).is_empty());
    assert_eq!(app.reminders_due(), 0);
    app.on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
    assert_eq!(saved_ids(&app), ["$e1"]);
    assert_eq!(app.reminders_due(), 1);

    // The session ends: over the login form nothing is listed and nothing fires.
    app.bookmarks.store.set_reminder(
        "!garden:example.org",
        "$e1",
        Some(friday().timestamp().as_second() + 90_000),
    );
    app.bookmarks.store.write(app.storage.as_ref()).unwrap();
    app.reset_session();
    assert!(saved_ids(&app).is_empty());
    app.bookmarks.clock = Clock::Fixed(friday() + jiff::SignedDuration::from_hours(2 * 24));
    app.saved_tick(TEXT_WAIT);
    assert_eq!(app.reminders_due(), 0);
    assert!(app.bookmarks.notices.is_empty());
    assert!(app.bookmarks.waiting.is_empty());
    // Nothing can be written from there either.
    app.bookmarks.store.write(app.storage.as_ref()).unwrap();
    assert!(file.exists());

    // The same account logs in again (its session had only ended on the
    // server): the list is there, and what came due meanwhile is due.
    app.on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
    assert_eq!(saved_ids(&app), ["$e1"]);
    assert_eq!(app.reminders_due(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn another_account_never_sees_the_list_which_is_put_aside() {
    let dir = scratch("other-account");
    let file = dir.join("saved.json");
    {
        let (mut app, _terminal, _commands) = connected();
        app.set_saved_file(&file);
        app.load_saved(ME);
        app.perform(Action::RemindMe);
        app.on_event(key(KeyCode::Enter));
    }
    let (handle, _commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
    app.bookmarks.clock = Clock::Fixed(friday() + jiff::SignedDuration::from_hours(24));
    app.set_saved_file(&file);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@other:example.org".into(),
    });
    assert!(saved_ids(&app).is_empty());
    assert_eq!(app.reminders_due(), 0);
    assert!(toast(&app).contains("another account"), "{}", toast(&app));
    assert!(!file.exists());
    assert!(dir.join("saved.json.other-account").exists());
    // What this account saves is its own, and the first account's stays aside.
    app.bookmarks
        .store
        .add(SavedItem {
            room_id: ROOM.into(),
            event_id: "$theirs".into(),
            thread: None,
            saved_at: 1,
            remind_at: None,
            done: false,
        })
        .unwrap();
    app.bookmarks.store.write(app.storage.as_ref()).unwrap();
    app.reset_session();
    app.on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
    assert!(saved_ids(&app).is_empty());
    assert!(dir.join("saved.json.other-account.1").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_list_of_a_newer_version_is_left_alone_and_nothing_can_be_saved() {
    let dir = scratch("newer");
    let file = dir.join("saved.json");
    let text = r#"{"version": 99, "owner": "@me:example.org", "items": []}"#;
    std::fs::write(&file, text).unwrap();
    let (mut app, _terminal, _commands) = connected();
    app.set_saved_file(&file);
    app.load_saved(ME);
    assert!(toast(&app).contains("newer"), "{}", toast(&app));
    app.perform(Action::SaveForLater);
    assert!(
        toast(&app).contains("Nothing can be saved"),
        "{}",
        toast(&app)
    );
    assert!(saved_ids(&app).is_empty());
    assert!(!app.rooms[0].messages[1].saved);
    app.perform(Action::RemindMe);
    assert!(app.modal.is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    let _ = std::fs::remove_dir_all(dir);
}
