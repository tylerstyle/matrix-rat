//! What the tests of the menus share: the demo or a connected account, a drawn screen to click on,
//! and [`choose`], which runs an entry by its words.
//!
//! The tests here are about a menu whose message or room goes away while it is open.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::Action;
use crate::app::question::About;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
use crate::menu::Run;
use crate::model::Message;

/// "Delete", which asks first.
pub(super) const DELETE: Run = Run::Do(Action::Delete);

pub(super) fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

/// Alt-↑: from the composer to the newest message, whatever the composer holds.
pub(super) fn alt_up() -> InputEvent {
    InputEvent::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT))
}

fn mouse(button: MouseButton, column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(button),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

pub(super) fn right(column: u16, row: u16) -> InputEvent {
    mouse(MouseButton::Right, column, row)
}

pub(super) fn left(column: u16, row: u16) -> InputEvent {
    mouse(MouseButton::Left, column, row)
}

pub(super) fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    format!("{}", terminal.backend())
}

/// Column and row of the first occurrence of `needle` on the screen.
pub(super) fn find(text: &str, needle: &str) -> (u16, u16) {
    for (row, line) in text.lines().enumerate() {
        if let Some(at) = line.find(needle) {
            let column = crate::text::width(&line[..at]) as u16;
            return (column, row as u16);
        }
    }
    panic!("{needle:?} is not on screen:\n{text}");
}

/// Whether one line of the screen has `left` and, after it, `right`.
pub(super) fn same_line(text: &str, left: &str, right: &str) -> bool {
    text.lines().any(|line| {
        line.find(left)
            .is_some_and(|at| line[at + left.len()..].contains(right))
    })
}

pub(super) fn demo() -> (App, Terminal<TestBackend>) {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    screen(&mut app, &mut terminal);
    (app, terminal)
}

pub(super) fn open_menu(app: &App) -> &Menu {
    match &app.modal {
        Some(Modal::Menu(menu)) => menu,
        other => panic!("no menu: {other:?}"),
    }
}

pub(super) fn labels(app: &App) -> Vec<String> {
    open_menu(app)
        .items
        .iter()
        .map(|item| item.label.clone())
        .collect()
}

/// Right-clicks on `needle` and draws the result.
pub(super) fn right_click(
    app: &mut App,
    terminal: &mut Terminal<TestBackend>,
    needle: &str,
) -> String {
    let text = screen(app, terminal);
    let (column, row) = find(&text, needle);
    app.on_event(right(column + 1, row));
    screen(app, terminal)
}

/// Clicks the entry `label` of the open menu.
pub(super) fn choose(app: &mut App, terminal: &mut Terminal<TestBackend>, label: &str) {
    let text = screen(app, terminal);
    let (rect, _) = open_menu(app).place(app.screen).unwrap();
    let row = text
        .lines()
        .enumerate()
        .skip(rect.y as usize)
        .take(rect.height as usize)
        .find(|(_, line)| {
            let inside: String = line
                .chars()
                .skip(rect.x as usize)
                .take(rect.width as usize)
                .collect();
            inside.contains(label)
        })
        .map(|(row, _)| row as u16)
        .unwrap_or_else(|| panic!("{label:?} is not in the menu:\n{text}"));
    app.clicks_apart();
    app.on_event(left(rect.x + 2, row));
}

pub(super) fn summary(id: &str, name: &str, category: RoomCategory) -> RoomSummary {
    RoomSummary {
        encrypted: false,
        id: id.into(),
        name: name.into(),
        category,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        unread: false,
        marked_unread: false,
        mention: false,
        mentions: 0,
        avatar: None,
        alias: None,
        direct: category == RoomCategory::Person,
        muted: false,
        call_participants: 0,
        lineage: Default::default(),
    }
}

pub(super) fn remote(id: &str, sender: &str, body: &str) -> Message {
    Message {
        id: id.into(),
        item: Some(ItemRef::Event(format!("${id}:example.org"))),
        sender: sender.into(),
        time: "12:00".into(),
        day: "Today".into(),
        body: body.into(),
        own: sender == "me",
        ..Message::default()
    }
}

pub(super) const ROOM: &str = "!a:example.org";

/// An account with two rooms, the first one open with `messages`.
pub(super) fn connected(
    messages: Vec<Message>,
) -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (handle, commands) = MatrixHandle::for_test();
    let config = crate::config::Config::default();
    let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary(ROOM, "Alpha", RoomCategory::Room),
        summary("!b:example.org", "Beta", RoomCategory::Room),
    ]));
    timeline(&mut app, messages);
    // Without previews, so that a message's text is on screen once.
    app.room_previews = false;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    screen(&mut app, &mut terminal);
    (app, terminal, commands)
}

pub(super) fn timeline(app: &mut App, messages: Vec<Message>) {
    app.on_matrix(MatrixEvent::Timeline {
        room_id: ROOM.into(),
        generation: app.generation,
        messages,
        reached_start: true,
        detached: None,
    });
}

pub(super) fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        seen.push(command.describe());
    }
    seen
}

#[test]
fn it_closes_when_the_message_or_the_room_goes_away() {
    let messages = vec![remote("1", "bob", "first"), remote("2", "me", "second")];
    let (mut app, mut terminal, mut commands) = connected(messages.clone());
    right_click(&mut app, &mut terminal, "second");
    assert!(labels(&app).contains(&"Copy link to message".to_owned()));

    // Messages arrive above and below: the menu stays with its message.
    let mut more = vec![remote("0", "bob", "older")];
    more.extend(messages.clone());
    more.push(remote("3", "bob", "newer"));
    timeline(&mut app, more.clone());
    assert!(app.modal.is_some());
    screen(&mut app, &mut terminal);
    sent(&mut commands);
    // ... and acts on it, wherever it is now.
    app.on_event(key(KeyCode::End));
    app.on_event(key(KeyCode::Up));
    let menu = open_menu(&app);
    assert_eq!(menu.items[menu.selected].label, "Delete");
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    app.is_seen();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands), [format!("Redact({ROOM})")]);
    assert_eq!(app.timeline.selected, Some(2));

    // The message is removed from the timeline: the menu goes with it.
    right_click(&mut app, &mut terminal, "second");
    more.retain(|message| message.id != "2");
    timeline(&mut app, more.clone());
    assert!(app.modal.is_none());

    // Another room is shown (the open one left the list).
    right_click(&mut app, &mut terminal, "newer");
    assert!(app.modal.is_some());
    app.on_matrix(MatrixEvent::Rooms(vec![summary(
        "!b:example.org",
        "Beta",
        RoomCategory::Room,
    )]));
    assert!(app.modal.is_none());
}

#[test]
fn a_message_deleted_by_someone_meanwhile_closes_its_menu() {
    let message = remote("1", "me", "soon gone");
    let (mut app, mut terminal, mut commands) = connected(vec![message.clone()]);
    sent(&mut commands);
    right_click(&mut app, &mut terminal, "soon gone");
    // Armed, even (Delete, above "Delete with a reason…").
    app.on_event(key(KeyCode::End));
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.window_asks(), Some(About::Entry(DELETE)));
    let mut deleted = message;
    deleted.kind = crate::model::MsgKind::Redacted;
    deleted.body = "Message deleted".into();
    timeline(&mut app, vec![deleted]);
    assert!(app.modal.is_none());
    app.on_event(key(KeyCode::Enter));
    let seen = sent(&mut commands);
    assert!(
        seen.iter().all(|command| !command.contains("Redact")),
        "{seen:?}"
    );
    assert!(app.pending_copy.is_none());
}

/// The chat is read anew while the menu is open (a jump to another message has arrived), and the
/// messages have other ids of the timeline's own then: the one this message had is its neighbour's.
#[test]
fn a_menu_is_still_its_messages_in_another_timeline() {
    for still_there in [true, false] {
        let messages = vec![remote("1", "me", "first"), remote("2", "me", "second")];
        let (mut app, mut terminal, mut commands) = connected(messages);
        right_click(&mut app, &mut terminal, "second");
        app.on_matrix(MatrixEvent::TimelineReset {
            room_id: ROOM.into(),
            generation: app.generation,
        });
        let mut messages = vec![Message {
            id: "2".into(),
            ..remote("1", "me", "first")
        }];
        messages.extend(still_there.then(|| Message {
            id: "3".into(),
            ..remote("2", "me", "second")
        }));
        timeline(&mut app, messages);
        sent(&mut commands);
        if !still_there {
            assert!(app.modal.is_none(), "its message is not there any more");
            continue;
        }
        choose(&mut app, &mut terminal, "Edit");
        assert_eq!(app.composer.text(), "second");
    }
}

/// A message that has no id of the timeline's own is found by its event, and not by its place.
#[test]
fn a_menu_stays_with_a_message_that_only_its_event_tells() {
    let unnamed = |event: &str, body: &str| Message {
        id: String::new(),
        ..remote(event, "me", body)
    };
    let messages = vec![unnamed("1", "first"), unnamed("2", "second")];
    let (mut app, mut terminal, _commands) = connected(messages.clone());
    right_click(&mut app, &mut terminal, "second");
    let mut more = vec![unnamed("0", "older")];
    more.extend(messages);
    timeline(&mut app, more);
    choose(&mut app, &mut terminal, "Edit");
    assert_eq!(app.composer.text(), "second");
}

#[test]
fn a_room_that_changed_or_left_the_list_closes_its_menu() {
    let (mut app, mut terminal, mut commands) = connected(vec![remote("1", "bob", "hello")]);
    let rooms = |beta: RoomCategory| {
        MatrixEvent::Rooms(vec![
            summary(ROOM, "Alpha", RoomCategory::Room),
            summary("!b:example.org", "Beta", beta),
        ])
    };
    // A favourite stops being one elsewhere while "Remove from favourites" is
    // on offer: the menu closes instead of adding it again.
    app.on_matrix(rooms(RoomCategory::Favourite));
    right_click(&mut app, &mut terminal, "Beta");
    assert!(labels(&app).contains(&"Remove from favourites".to_owned()));
    sent(&mut commands);
    app.on_matrix(rooms(RoomCategory::Room));
    assert!(app.modal.is_none());
    // Behind the menu's back: checked again when run.
    app.on_matrix(rooms(RoomCategory::Favourite));
    right_click(&mut app, &mut terminal, "Beta");
    app.rooms[1].kind = RoomKind::Room;
    choose(&mut app, &mut terminal, "Remove from favourites");
    assert!(app.modal.is_none());
    assert!(sent(&mut commands).is_empty());

    // The list is narrowed to something the room is not part of (here by the
    // filter; a space does the same): the menu closes with the next update,
    // and an entry run before that does nothing rather than half of its work.
    right_click(&mut app, &mut terminal, "Beta");
    app.sidebar.filter = "alp".into();
    app.on_matrix(rooms(RoomCategory::Room));
    assert!(app.modal.is_none());
    app.sidebar.filter.clear();
    right_click(&mut app, &mut terminal, "Beta");
    app.sidebar.filter = "alp".into();
    let before = (app.focus, app.sidebar.cursor, app.active);
    for entry in ["Room info", "Open"] {
        if app.modal.is_none() {
            app.sidebar.filter.clear();
            right_click(&mut app, &mut terminal, "Beta");
            app.sidebar.filter = "alp".into();
        }
        let at = labels(&app)
            .iter()
            .position(|label| label == entry)
            .unwrap();
        app.run_menu_at(at);
        assert!(app.modal.is_none(), "{entry}");
        assert_eq!(
            (app.focus, app.sidebar.cursor, app.active),
            before,
            "{entry}"
        );
    }
    assert!(sent(&mut commands).is_empty());

    // Listed: focus and cursor are where they were after a room action.
    app.sidebar.filter.clear();
    screen(&mut app, &mut terminal);
    let before = (app.focus, app.sidebar.cursor);
    right_click(&mut app, &mut terminal, "Beta");
    choose(&mut app, &mut terminal, "Room info");
    assert!(matches!(app.modal, Some(Modal::RoomInfo(_))));
    assert_eq!((app.focus, app.sidebar.cursor), before);
}
