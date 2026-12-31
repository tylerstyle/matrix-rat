//! Saved messages and reminders, from the key to the notification, with a fake worker and a clock
//! that stands still.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::Pane;
use crate::config::Config;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::matrix::{MatrixEvent, MatrixHandle};
use crate::model::{ItemRef, Room, RoomKind};
use crate::notify::NotifyMode;
use crate::saved::Clock;
use crate::saved::tests::friday;
use crate::ui;

const ROOM: &str = "!garden:example.org";

fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn click(col: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    format!("{}", terminal.backend())
}

fn find(text: &str, needle: &str) -> (u16, u16) {
    for (row, line) in text.lines().enumerate() {
        if let Some(byte) = line.find(needle) {
            // The backend prints a quote before each row.
            let col = crate::text::width(&line[..byte]).saturating_sub(1);
            return (col as u16, row as u16);
        }
    }
    panic!("{needle:?} not on screen:\n{text}");
}

fn toast(app: &App) -> &str {
    app.toast
        .as_ref()
        .map(|(text, _)| text.as_str())
        .unwrap_or("")
}

fn message(n: usize, sender: &str, body: &str) -> Message {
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
fn connected() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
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

fn fetches(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(u64, Vec<(String, String)>)> {
    let mut out = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::Saved(SavedCmd::Fetch { request, items }) = command {
            out.push((request, items));
        }
    }
    out
}

fn text_of(event: &str, sender: &str, snippet: &str) -> SavedDetails {
    SavedDetails {
        room_id: ROOM.into(),
        event_id: event.into(),
        sender: sender.into(),
        sender_id: Some(format!("@{}:example.org", sender.to_lowercase())),
        snippet: snippet.into(),
        text: SavedText::Text,
    }
}

fn answer(app: &mut App, request: u64, items: Vec<SavedDetails>) {
    app.on_matrix(MatrixEvent::Saved(SavedEvent::Details { request, items }));
}

fn popup(app: &App) -> &SavedPopup {
    match &app.modal {
        Some(Modal::Saved(popup)) => popup,
        other => panic!("no saved popup: {other:?}"),
    }
}

fn form(app: &App) -> &RemindForm {
    match &popup(app).stage {
        Stage::Remind(form) => form,
        Stage::List => panic!("the list, not the form"),
    }
}

/// Moves the clock on by `secs`.
fn later(app: &mut App, secs: i64) {
    app.bookmarks.clock = Clock::Fixed(friday() + jiff::SignedDuration::from_secs(secs));
}

fn saved_ids(app: &App) -> Vec<&str> {
    app.bookmarks
        .store
        .items()
        .iter()
        .map(|item| item.event_id.as_str())
        .collect()
}

#[test]
fn the_key_saves_the_selected_message_and_marks_it_and_again_unsaves_it() {
    let (mut app, mut terminal, _commands) = connected();
    app.on_event(key(KeyCode::Char('b')));
    assert_eq!(saved_ids(&app), ["$e1"]);
    assert_eq!(app.bookmarks.store.items()[0].room_id, ROOM);
    assert_eq!(
        app.bookmarks.store.items()[0].saved_at,
        friday().timestamp().as_second()
    );
    assert!(
        toast(&app).contains("Saved for later (B"),
        "{}",
        toast(&app)
    );
    assert!(app.rooms[0].messages[1].saved);
    assert!(!app.rooms[0].messages[0].saved);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("under the pot (saved)"), "{text}");

    app.on_event(key(KeyCode::Char('b')));
    assert!(saved_ids(&app).is_empty());
    assert!(toast(&app).contains("Removed"), "{}", toast(&app));
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("(saved)"), "{text}");
}

#[test]
fn the_mark_comes_back_when_the_messages_of_the_room_arrive_again() {
    let (mut app, _terminal, _commands) = connected();
    app.perform(Action::SaveForLater);
    let fresh = vec![
        message(0, "Ann", "water the tomatoes"),
        message(1, "Bob", "the shed key is under the pot"),
    ];
    app.rooms[0].messages = fresh;
    assert!(!app.rooms[0].messages[1].saved);
    app.sync_saved_flags(ROOM);
    assert!(app.rooms[0].messages[1].saved);
}

#[test]
fn what_is_no_sent_message_cannot_be_saved() {
    let (mut app, _terminal, _commands) = connected();
    app.rooms[0].messages[1].state = SendState::Sending;
    app.perform(Action::SaveForLater);
    assert!(saved_ids(&app).is_empty());
    assert!(toast(&app).contains("cannot be saved"), "{}", toast(&app));
    app.rooms[0].messages[1].state = SendState::Sent;
    app.rooms[0].messages[1].kind = MsgKind::Redacted;
    app.perform(Action::SaveForLater);
    assert!(saved_ids(&app).is_empty());
    app.timeline.selected = None;
    app.perform(Action::SaveForLater);
    assert!(toast(&app).contains("No message"), "{}", toast(&app));
}

#[test]
fn the_menu_and_the_palette_offer_saving_and_the_reminder() {
    let (mut app, mut terminal, _commands) = connected();
    let labels = |app: &App| -> Vec<String> {
        match &app.modal {
            Some(Modal::Menu(menu)) => menu.items.iter().map(|it| it.label.clone()).collect(),
            other => panic!("no menu: {other:?}"),
        }
    };
    app.perform(Action::ContextMenu);
    let offered = labels(&app);
    assert!(
        offered.contains(&"Save for later".to_owned()),
        "{offered:?}"
    );
    assert!(offered.contains(&"Remind me…".to_owned()), "{offered:?}");
    // Chosen with the keyboard: down to the entry, Enter.
    let at = offered.iter().position(|l| l == "Save for later").unwrap();
    for _ in 0..at {
        app.on_event(key(KeyCode::Down));
    }
    app.on_event(key(KeyCode::Enter));
    screen(&mut app, &mut terminal);
    assert_eq!(saved_ids(&app), ["$e1"]);
    // Saved: the menu offers to take it off the list.
    app.perform(Action::ContextMenu);
    let offered = labels(&app);
    assert!(
        offered.contains(&"Remove from saved".to_owned()),
        "{offered:?}"
    );
    app.modal = None;

    let entries = crate::palette::Palette::open(app.palette_context()).entries;
    let titled = |title: &str| {
        entries
            .iter()
            .find(|entry| entry.title == title)
            .unwrap_or_else(|| panic!("no palette entry {title:?}"))
    };
    assert!(titled("Remove message from saved").enabled);
    assert!(titled("Remind me of this message…").enabled);
    assert!(titled("Saved messages and reminders").enabled);
    // Without a chat the list is still there; the message entries are not.
    app.timeline.selected = None;
    let entries = crate::palette::Palette::open(app.palette_context()).entries;
    let entry = |title: &str| entries.iter().find(|entry| entry.title == title).unwrap();
    assert!(!entry("Save message for later").enabled);
    assert!(entry("Saved messages and reminders").enabled);
}

/// From the loaded messages, the sender of a saved message is named as in the
/// timeline: with the id where someone else goes by the same name.
#[test]
fn a_saved_message_of_one_of_two_of_a_name_names_them_with_the_id() {
    let (mut app, _terminal, _commands) = connected();
    let bob = &mut app.rooms[0].messages[1];
    bob.sender_id = Some("@bob:elsewhere.org".into());
    bob.sender_ambiguous = true;
    let item = SavedItem {
        room_id: ROOM.into(),
        event_id: "$e1".into(),
        thread: None,
        saved_at: 0,
        remind_at: None,
        done: false,
    };
    let details = app.demo_saved_details(&item);
    assert_eq!(details.sender, "Bob (@bob:elsewhere.org)");
}

#[test]
fn the_list_shows_room_sender_text_and_times_newest_saved_first() {
    let (mut app, mut terminal, mut commands) = connected();
    app.perform(Action::SaveForLater);
    later(&mut app, 60);
    app.timeline.selected = Some(2);
    app.perform(Action::SaveForLater);
    app.bookmarks
        .store
        .set_reminder(ROOM, "$e1", Some(friday().timestamp().as_second() + 7200));
    assert_eq!(saved_ids(&app), ["$e2", "$e1"]);

    app.on_event(key(KeyCode::Char('B')));
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Saved messages"), "{text}");
    // Nothing of the messages is kept by the app: the worker is asked.
    let asked = fetches(&mut commands);
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].1,
        [
            (ROOM.to_owned(), "$e2".to_owned()),
            (ROOM.to_owned(), "$e1".to_owned())
        ]
    );
    assert!(text.contains("Garden"), "{text}");
    assert!(text.contains("saved today 14:31"), "{text}");
    assert!(text.contains("saved today 14:30"), "{text}");
    assert!(text.contains("today 16:30"), "{text}");
    assert!(popup(&app).details.is_empty());
    // Asked once, however often it is drawn or ticked.
    app.saved_tick(TEXT_WAIT);
    assert!(fetches(&mut commands).is_empty());

    answer(
        &mut app,
        asked[0].0,
        vec![
            text_of("$e2", "Ann", "see you on Sunday"),
            text_of("$e1", "Bob", "the shed key is under the pot"),
        ],
    );
    let text = screen(&mut app, &mut terminal);
    let first = find(&text, "see you on Sunday").1;
    let second = find(&text, "the shed key is under the pot").1;
    assert!(first < second, "{text}");
    assert!(text.contains("Garden · Ann"), "{text}");
    assert!(text.contains("Garden · Bob"), "{text}");
}

#[test]
fn enter_goes_to_the_message_through_the_jump_to_a_message_that_is_not_loaded() {
    let (mut app, mut terminal, mut commands) = connected();
    app.bookmarks
        .store
        .add(SavedItem {
            room_id: "!other:example.org".into(),
            event_id: "$far".into(),
            thread: Some("$root".into()),
            saved_at: 5,
            remind_at: None,
            done: false,
        })
        .unwrap();
    app.perform(Action::OpenSaved);
    screen(&mut app, &mut terminal);
    while commands.try_recv().is_ok() {}
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    let mut opened = Vec::new();
    while let Ok(command) = commands.try_recv() {
        opened.push(command.describe());
    }
    assert!(
        opened
            .iter()
            .any(|shown| shown.starts_with("OpenEvent(!other:example.org")),
        "{opened:?}"
    );
    let pending = app.pending_jump.as_ref().expect("a jump under way");
    assert_eq!(pending.event_id, "$far");
    assert_eq!(pending.thread_root.as_deref(), Some("$root"));
}

#[test]
fn a_click_on_a_row_goes_to_a_loaded_message_at_once() {
    let (mut app, mut terminal, mut commands) = connected();
    app.timeline.selected = Some(0);
    app.perform(Action::SaveForLater);
    app.timeline.selected = Some(2);
    app.perform(Action::OpenSaved);
    let asked = fetches(&mut commands);
    answer(
        &mut app,
        asked[0].0,
        vec![text_of("$e0", "Ann", "water the tomatoes")],
    );
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "water the tomatoes");
    app.on_event(click(col, row));
    assert!(app.modal.is_none());
    assert_eq!(app.timeline.selected, Some(0));
    assert_eq!(app.focus, Pane::Timeline);
}

#[test]
fn del_and_the_remove_mark_take_a_message_off_the_list() {
    let (mut app, mut terminal, _commands) = connected();
    for index in 0..3 {
        app.timeline.selected = Some(index);
        app.perform(Action::SaveForLater);
    }
    app.perform(Action::OpenSaved);
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Delete));
    assert_eq!(saved_ids(&app), ["$e2", "$e0"]);
    assert!(!app.rooms[0].messages[1].saved);
    assert!(matches!(app.modal, Some(Modal::Saved(_))));
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, " remove ");
    app.on_event(click(col + 1, row));
    assert_eq!(saved_ids(&app), ["$e0"]);
    // The highlighted one went with Del: another is taken off once it is chosen.
    app.on_event(key(KeyCode::Delete));
    assert_eq!(saved_ids(&app), ["$e0"]);
    screen(&mut app, &mut terminal);
    app.settle_rows();
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Delete));
    assert!(saved_ids(&app).is_empty());
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("No saved messages"), "{text}");
    // Nothing to act on: nothing happens.
    app.on_event(key(KeyCode::Delete));
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Char('r')));
    assert!(matches!(popup(&app).stage, Stage::List));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

#[test]
fn a_room_that_was_left_and_a_deleted_message_are_shown_as_such_and_can_be_removed() {
    let (mut app, mut terminal, mut commands) = connected();
    for (room, event) in [("!left:example.org", "$gone"), (ROOM, "$deleted")] {
        app.bookmarks
            .store
            .add(SavedItem {
                room_id: room.into(),
                event_id: event.into(),
                thread: None,
                saved_at: 5,
                remind_at: None,
                done: false,
            })
            .unwrap();
    }
    app.perform(Action::OpenSaved);
    let asked = fetches(&mut commands);
    let mut deleted = text_of("$deleted", "Bob", "");
    deleted.text = SavedText::Redacted;
    let mut gone = text_of("$gone", "", "");
    gone.room_id = "!left:example.org".into();
    gone.sender_id = None;
    gone.text = SavedText::RoomGone;
    answer(&mut app, asked[0].0, vec![deleted, gone]);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("message deleted"), "{text}");
    assert!(text.contains("a room you left"), "{text}");
    // Going there says why not, and the entry stays to be removed.
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert!(
        toast(&app).contains("no longer available"),
        "{}",
        toast(&app)
    );
    app.perform(Action::OpenSaved);
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Delete));
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Delete));
    assert!(saved_ids(&app).is_empty());
}

#[test]
fn a_message_of_an_ignored_user_shows_nothing_of_them() {
    let (mut app, mut terminal, mut commands) = connected();
    app.ignored_users.insert("@bob:example.org".into());
    app.perform(Action::SaveForLater);
    app.perform(Action::OpenSaved);
    let asked = fetches(&mut commands);
    answer(
        &mut app,
        asked[0].0,
        vec![text_of("$e1", "Bob", "the shed key is under the pot")],
    );
    let text = screen(&mut app, &mut terminal);
    // The popup covers the room's messages.
    assert!(text.contains("Ignored user"), "{text}");
    assert!(!text.contains("Garden · Bob"), "{text}");
}

#[test]
fn a_full_list_says_so_and_takes_no_more() {
    let (mut app, _terminal, _commands) = connected();
    for n in 0..crate::saved::MAX_SAVED {
        app.bookmarks
            .store
            .add(SavedItem {
                room_id: ROOM.into(),
                event_id: format!("$x{n}"),
                thread: None,
                saved_at: 1,
                remind_at: None,
                done: false,
            })
            .unwrap();
    }
    app.perform(Action::SaveForLater);
    assert!(toast(&app).contains("full (500"), "{}", toast(&app));
    assert!(!app.bookmarks.store.contains(ROOM, "$e1"));
    app.perform(Action::RemindMe);
    assert!(app.modal.is_none());
    assert!(toast(&app).contains("full (500"), "{}", toast(&app));
}

#[test]
fn a_fixed_choice_sets_the_reminder_and_saves_the_message_with_it() {
    let (mut app, mut terminal, _commands) = connected();
    app.perform(Action::RemindMe);
    let text = screen(&mut app, &mut terminal);
    for choice in Preset::ALL {
        assert!(text.contains(choice.label()), "{text}");
    }
    assert!(!text.contains("no reminder"), "{text}");
    // Nothing is saved before a time is chosen.
    assert!(saved_ids(&app).is_empty());
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(saved_ids(&app), ["$e1"]);
    assert_eq!(
        app.bookmarks.store.items()[0].remind_at,
        Some(friday().timestamp().as_second() + 3600)
    );
    assert_eq!(toast(&app), "Reminder set for today 15:30");
    assert!(app.rooms[0].messages[1].saved);
}

#[test]
fn leaving_the_form_saves_nothing() {
    let (mut app, _terminal, _commands) = connected();
    app.perform(Action::RemindMe);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert!(saved_ids(&app).is_empty());
}

#[test]
fn a_typed_time_is_taken_and_one_that_is_not_understood_stays_with_its_reason() {
    let (mut app, mut terminal, _commands) = connected();
    app.perform(Action::RemindMe);
    // Typing anywhere goes to the field.
    type_text(&mut app, "soon");
    assert_eq!(form(&app).selected, RemindForm::TYPED);
    app.on_event(key(KeyCode::Enter));
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Not understood"), "{text}");
    assert!(saved_ids(&app).is_empty());
    for _ in 0..4 {
        app.on_event(key(KeyCode::Backspace));
    }
    assert_eq!(form(&app).error, None);
    type_text(&mut app, "tomorrow 8:15");
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    let at = friday().timestamp().as_second() + (17 * 60 + 45) * 60;
    assert_eq!(app.bookmarks.store.items()[0].remind_at, Some(at));
    assert_eq!(toast(&app), "Reminder set for tomorrow 08:15");
}

#[test]
fn a_time_can_be_pasted_and_a_click_chooses() {
    let (mut app, mut terminal, _commands) = connected();
    app.perform(Action::RemindMe);
    app.on_event(InputEvent::Paste("2h\nmore".into()));
    assert_eq!(form(&app).input.as_str(), "2h");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        app.bookmarks.store.items()[0].remind_at,
        Some(friday().timestamp().as_second() + 7200)
    );
    // From the list: the form has a row that takes the reminder away.
    app.perform(Action::OpenSaved);
    app.on_event(key(KeyCode::Char('r')));
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "in 3 hours");
    app.on_event(click(col + 1, row));
    assert!(matches!(popup(&app).stage, Stage::List));
    assert_eq!(
        app.bookmarks.store.items()[0].remind_at,
        Some(friday().timestamp().as_second() + 3 * 3600)
    );
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, " remind ");
    app.on_event(click(col + 1, row));
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "no reminder");
    app.on_event(click(col + 1, row));
    assert_eq!(app.bookmarks.store.items()[0].remind_at, None);
    assert_eq!(toast(&app), "Reminder removed");
    // Esc in the form goes back to the list, then closes.
    app.on_event(key(KeyCode::Char('r')));
    assert!(matches!(popup(&app).stage, Stage::Remind(_)));
    app.on_event(key(KeyCode::Esc));
    assert!(matches!(popup(&app).stage, Stage::List));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
}

/// The selected message saved, with a reminder in an hour.
fn with_reminder() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (mut app, terminal, mut commands) = connected();
    app.perform(Action::SaveForLater);
    app.bookmarks
        .store
        .set_reminder(ROOM, "$e1", Some(friday().timestamp().as_second() + 3600));
    app.toast = None;
    while commands.try_recv().is_ok() {}
    (app, terminal, commands)
}

#[test]
fn a_due_reminder_notifies_with_the_text_and_shows_in_the_status_line() {
    let (mut app, mut terminal, mut commands) = with_reminder();
    later(&mut app, 3599);
    app.saved_tick(TEXT_WAIT);
    assert!(fetches(&mut commands).is_empty());
    assert_eq!(app.reminders_due(), 0);

    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(toast(&app), "A reminder is due");
    assert_eq!(app.reminders_due(), 1);
    // The text is asked for; the notification waits for it.
    let asked = fetches(&mut commands);
    assert_eq!(asked[0].1, [(ROOM.to_owned(), "$e1".to_owned())]);
    assert!(app.bookmarks.notices.is_empty());
    answer(
        &mut app,
        asked[0].0,
        vec![text_of("$e1", "Bob", "the shed key is under the pot")],
    );
    assert_eq!(app.bookmarks.notices.len(), 1);
    let (title, text) = crate::notify::reminder_title_and_text(&app.bookmarks.notices[0], true);
    assert_eq!(title, "Reminder: Garden");
    assert_eq!(text, "Bob: the shed key is under the pot");
    // Once.
    app.saved_tick(TEXT_WAIT);
    assert_eq!(app.bookmarks.notices.len(), 1);
    assert!(fetches(&mut commands).is_empty());

    app.toast = None;
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("1 reminder due"), "{text}");
    // In the list it is marked due.
    app.perform(Action::OpenSaved);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("due since today 15:30"), "{text}");
}

#[test]
fn with_previews_off_the_notification_holds_nothing_of_the_message() {
    let (mut app, _terminal, mut commands) = with_reminder();
    app.notification_preview = false;
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    // Not even asked for.
    assert!(fetches(&mut commands).is_empty());
    assert_eq!(app.bookmarks.notices.len(), 1);
    let notice = &app.bookmarks.notices[0].notice;
    assert!(notice.body.is_empty() && notice.sender.is_empty());
    let ready = app.take_notices_with_icons();
    assert!(!ready.preview);
    assert_eq!(ready.reminders.len(), 1);
    let (title, text) = crate::notify::reminder_title_and_text(&ready.reminders[0].0, false);
    assert_eq!(
        (title.as_str(), text.as_str()),
        ("matrix-rat", "A reminder is due")
    );
    assert!(app.bookmarks.notices.is_empty());
}

#[test]
fn do_not_disturb_and_notifications_off_hold_the_notification_back_but_not_the_entry() {
    for quiet in [true, false] {
        let (mut app, mut terminal, mut commands) = with_reminder();
        if quiet {
            app.do_not_disturb = true;
        } else {
            app.notify_mode = NotifyMode::Off;
        }
        later(&mut app, 4000);
        app.saved_tick(TEXT_WAIT);
        assert!(fetches(&mut commands).is_empty());
        assert!(app.bookmarks.notices.is_empty());
        assert_eq!(app.reminders_due(), 1);
        app.toast = None;
        let text = screen(&mut app, &mut terminal);
        // Beside "do not disturb" there is room for the short form only.
        let shown = if quiet {
            "disturb  1 due"
        } else {
            "1 reminder due"
        };
        assert!(text.contains(shown), "{text}");
    }
}

#[test]
fn do_not_disturb_turned_on_while_the_text_is_awaited_holds_the_notification_back() {
    let (mut app, _terminal, mut commands) = with_reminder();
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    let asked = fetches(&mut commands);
    app.do_not_disturb = true;
    answer(&mut app, asked[0].0, vec![text_of("$e1", "Bob", "text")]);
    assert!(app.bookmarks.notices.is_empty());
}

/// The status line and the list of saved messages tell of it at once, so it can be dealt
/// with before the notification is out.
#[test]
fn a_reminder_dealt_with_while_its_text_is_awaited_is_not_notified_of() {
    type Deals = fn(&mut SavedStore);
    let due = friday().timestamp().as_second() + 3600;
    let deals: [(&str, Deals); 3] = [
        ("removed", |store| {
            store.remove(ROOM, "$e1");
        }),
        ("set to another time", |store| {
            store.set_reminder(ROOM, "$e1", Some(friday().timestamp().as_second() + 7200));
        }),
        ("done", |store| {
            store.visited(ROOM, "$e1", friday().timestamp().as_second() + 3600);
        }),
    ];
    for (what, deal) in deals {
        for comes in [true, false] {
            let (mut app, _terminal, mut commands) = with_reminder();
            later(&mut app, 3600);
            app.saved_tick(TEXT_WAIT);
            let asked = fetches(&mut commands);
            assert_eq!(app.bookmarks.store.due(due).count(), 1);
            deal(&mut app.bookmarks.store);
            assert_eq!(app.bookmarks.store.due(due).count(), 0, "{what}");
            if comes {
                answer(&mut app, asked[0].0, vec![text_of("$e1", "Bob", "text")]);
            }
            app.saved_tick(Duration::ZERO);
            assert!(app.bookmarks.notices.is_empty(), "{what}, text: {comes}");
        }
    }
}

#[test]
fn a_text_that_does_not_come_does_not_hold_the_notification_back_for_ever() {
    let (mut app, _terminal, mut commands) = with_reminder();
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(fetches(&mut commands).len(), 1);
    assert!(app.bookmarks.notices.is_empty());
    // The wait is over.
    app.saved_tick(Duration::ZERO);
    assert_eq!(app.bookmarks.notices.len(), 1);
    assert!(app.bookmarks.notices[0].notice.body.is_empty());
    let (title, text) = crate::notify::reminder_title_and_text(&app.bookmarks.notices[0], true);
    assert_eq!(title, "Reminder: Garden");
    assert_eq!(text, "A saved message is due");
    // A late answer does not notify again.
    answer(&mut app, 1, vec![text_of("$e1", "Bob", "late")]);
    assert_eq!(app.bookmarks.notices.len(), 1);
}

#[test]
fn a_message_that_cannot_be_read_gives_no_text_to_the_notification() {
    let (mut app, _terminal, mut commands) = with_reminder();
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    let asked = fetches(&mut commands);
    let mut deleted = text_of("$e1", "Bob", "[message deleted]");
    deleted.text = SavedText::Redacted;
    answer(&mut app, asked[0].0, vec![deleted]);
    assert!(app.bookmarks.notices[0].notice.body.is_empty());
    assert!(app.bookmarks.notices[0].notice.sender.is_empty());
}

#[test]
fn a_click_on_the_status_line_goes_to_the_message_and_the_reminder_is_done() {
    let (mut app, mut terminal, _commands) = with_reminder();
    app.timeline.selected = Some(2);
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    app.toast = None;
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "1 reminder due");
    app.on_event(click(col + 2, row));
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(app.reminders_due(), 0);
    assert!(app.bookmarks.store.items()[0].done);
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("reminder due"), "{text}");
    // It stays in the list, as done, until removed.
    app.perform(Action::OpenSaved);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("done"), "{text}");
    assert_eq!(saved_ids(&app), ["$e1"]);
}

#[test]
fn with_several_due_the_status_line_opens_the_list_at_a_due_one() {
    let (mut app, mut terminal, _commands) = with_reminder();
    for (index, at) in [(0, 100), (2, 5000)] {
        app.timeline.selected = Some(index);
        app.perform(Action::SaveForLater);
        let event = format!("$e{index}");
        app.bookmarks
            .store
            .set_reminder(ROOM, &event, Some(friday().timestamp().as_second() + at));
    }
    // Newest saved first: $e2 (waits), $e0 (due), $e1 (due).
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    app.toast = None;
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "2 reminders due");
    app.on_event(click(col + 2, row));
    assert_eq!(popup(&app).place.selected, 1);
}

fn clicked(app: &mut App, room_id: &str, event: Option<&str>) {
    app.on_matrix(MatrixEvent::NoticeClicked {
        room_id: room_id.into(),
        event: event.map(|event_id| (event_id.to_owned(), None)),
    });
}

fn news(app: &mut App) {
    app.on_matrix(MatrixEvent::Notice(Notice {
        room_id: ROOM.into(),
        room: "Garden".into(),
        sender: "Ann".into(),
        body: "news".into(),
        highlight: false,
        thread: None,
    }));
}

#[test]
fn a_click_goes_where_its_own_notification_pointed_whatever_came_after_it() {
    // A message's notification and a reminder's for the same room, shown in
    // either order and clicked in either order, with and without previews.
    for case in 0..8 {
        let (preview, reminder_first, click_reminder_first) =
            (case & 1 == 0, case & 2 == 0, case & 4 == 0);
        let (mut app, _terminal, mut commands) = with_reminder();
        app.notification_preview = preview;
        app.window_focused = false;
        app.timeline.selected = Some(2);
        if !reminder_first {
            news(&mut app);
        }
        later(&mut app, 3600);
        app.saved_tick(TEXT_WAIT);
        if preview {
            let asked = fetches(&mut commands);
            answer(&mut app, asked[0].0, vec![text_of("$e1", "Bob", "text")]);
        }
        if reminder_first {
            news(&mut app);
        }
        let ready = app.take_notices_with_icons();
        assert_eq!(ready.items.len(), 1, "case {case}");
        assert_eq!(ready.reminders.len(), 1, "case {case}");
        // What each notification is given to carry.
        let due = &ready.reminders[0].0;
        assert_eq!(due.notice.room_id, ROOM);
        assert_eq!(due.event, Some(("$e1".to_owned(), None)));

        let done = |app: &App| app.bookmarks.store.items()[0].done;
        if click_reminder_first {
            clicked(&mut app, ROOM, Some("$e1"));
            assert_eq!(app.timeline.selected, Some(1), "case {case}");
            assert!(done(&app), "case {case}");
            app.timeline.selected = Some(2);
            clicked(&mut app, ROOM, None);
            assert_eq!(app.timeline.selected, Some(2), "case {case}");
        } else {
            clicked(&mut app, ROOM, None);
            assert_eq!(app.timeline.selected, Some(2), "case {case}");
            assert!(!done(&app), "case {case}");
            clicked(&mut app, ROOM, Some("$e1"));
            assert_eq!(app.timeline.selected, Some(1), "case {case}");
            assert!(done(&app), "case {case}");
        }
    }
}

#[test]
fn two_reminders_in_one_room_each_go_to_their_own_message() {
    for preview in [true, false] {
        let (mut app, _terminal, mut commands) = with_reminder();
        app.notification_preview = preview;
        app.timeline.selected = Some(0);
        app.perform(Action::SaveForLater);
        app.bookmarks
            .store
            .set_reminder(ROOM, "$e0", Some(friday().timestamp().as_second() + 100));
        app.timeline.selected = Some(2);
        later(&mut app, 3600);
        app.saved_tick(TEXT_WAIT);
        if preview {
            // One question for both.
            let asked = fetches(&mut commands);
            assert_eq!(asked.len(), 1);
            answer(
                &mut app,
                asked[0].0,
                vec![text_of("$e0", "Ann", "a"), text_of("$e1", "Bob", "b")],
            );
        }
        let ready = app.take_notices_with_icons();
        let mut events: Vec<String> = ready
            .reminders
            .iter()
            .filter_map(|(due, _)| due.event.clone())
            .map(|(event_id, _)| event_id)
            .collect();
        events.sort();
        assert_eq!(events, ["$e0", "$e1"]);
        let done = |app: &App, event: &str| app.bookmarks.store.get(ROOM, event).unwrap().done;
        // The later one first.
        clicked(&mut app, ROOM, Some("$e1"));
        assert_eq!(app.timeline.selected, Some(1));
        assert!(done(&app, "$e1") && !done(&app, "$e0"));
        clicked(&mut app, ROOM, Some("$e0"));
        assert_eq!(app.timeline.selected, Some(0));
        assert!(done(&app, "$e0"));
    }
}

#[test]
fn a_click_on_the_notification_of_a_message_that_is_saved_no_more_opens_its_room() {
    let (mut app, _terminal, _commands) = with_reminder();
    app.notification_preview = false;
    app.timeline.selected = Some(2);
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    app.bookmarks.store.remove(ROOM, "$e1");
    clicked(&mut app, ROOM, Some("$e1"));
    assert_eq!(app.timeline.selected, Some(2));
    assert!(app.modal.is_none());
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

fn save_with_reminder(app: &mut App, event: &str, room: &str, after: i64) {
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

#[test]
fn many_reminders_due_together_give_one_toast_and_one_notification_that_names_none() {
    let (mut app, _terminal, mut commands) = connected();
    for n in 0..5 {
        save_with_reminder(&mut app, &format!("$x{n}"), ROOM, 10);
    }
    later(&mut app, 60);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(toast(&app), "5 reminders are due");
    // Nothing is asked: nothing of the messages is shown.
    assert!(fetches(&mut commands).is_empty());
    assert_eq!(app.bookmarks.notices.len(), 1);
    let due = &app.bookmarks.notices[0];
    assert_eq!((due.count, due.event.clone()), (5, None));
    assert!(due.notice.room_id.is_empty() && due.notice.room.is_empty());
    let (title, text) = crate::notify::reminder_title_and_text(due, true);
    assert_eq!(
        (title.as_str(), text.as_str()),
        ("matrix-rat", "5 reminders are due")
    );
    app.saved_tick(TEXT_WAIT);
    assert_eq!(app.bookmarks.notices.len(), 1);
    // A click on it opens the list, at a due one.
    clicked(&mut app, "", None);
    assert!(matches!(popup(&app).stage, Stage::List));
}

#[test]
fn a_reminder_is_told_without_its_text_where_the_connection_stops() {
    let (mut app, _terminal, mut commands) = connected();
    save_with_reminder(&mut app, "$x1", ROOM, 10);
    later(&mut app, 60);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(fetches(&mut commands).len(), 1);
    app.on_worker_crashed(true);
    app.saved_tick(TEXT_WAIT);
    assert!(app.bookmarks.notices.is_empty(), "it waits as long as ever");
    app.saved_tick(Duration::ZERO);
    assert_eq!(app.bookmarks.notices.len(), 1);

    // There is nobody to ask now, and nothing to wait for.
    save_with_reminder(&mut app, "$x2", ROOM, 70);
    later(&mut app, 120);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(app.bookmarks.notices.len(), 2);
}

#[test]
fn a_few_reminders_due_together_are_asked_about_in_one_question() {
    let (mut app, _terminal, mut commands) = connected();
    for n in 0..3 {
        save_with_reminder(&mut app, &format!("$x{n}"), ROOM, 10);
    }
    later(&mut app, 60);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(toast(&app), "3 reminders are due");
    let asked = fetches(&mut commands);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1.len(), 3);
    // The worker answers message by message.
    answer(&mut app, asked[0].0, vec![text_of("$x1", "Ann", "one")]);
    assert_eq!(app.bookmarks.notices.len(), 1);
    assert_eq!(app.bookmarks.notices[0].notice.body, "one");
    assert_eq!(app.bookmarks.waiting.len(), 1);
    answer(
        &mut app,
        asked[0].0,
        vec![text_of("$x0", "Ann", "zero"), text_of("$x2", "Ann", "two")],
    );
    assert_eq!(app.bookmarks.notices.len(), 3);
    assert!(app.bookmarks.waiting.is_empty());
    // An answer said twice notifies once.
    answer(&mut app, asked[0].0, vec![text_of("$x1", "Ann", "one")]);
    assert_eq!(app.bookmarks.notices.len(), 3);
    // Those the worker never answers for go out without text when the wait is over.
    let (mut app, _terminal, mut commands) = connected();
    for n in 0..2 {
        save_with_reminder(&mut app, &format!("$x{n}"), ROOM, 10);
    }
    later(&mut app, 60);
    app.saved_tick(TEXT_WAIT);
    let asked = fetches(&mut commands);
    answer(&mut app, asked[0].0, vec![text_of("$x1", "Ann", "one")]);
    app.saved_tick(Duration::ZERO);
    assert_eq!(app.bookmarks.notices.len(), 2);
    assert!(app.bookmarks.notices[1].notice.body.is_empty());
    assert_eq!(
        app.bookmarks.notices[1].event,
        Some(("$x0".to_owned(), None))
    );
}

#[test]
fn nothing_is_asked_before_the_rooms_are_known_and_a_room_that_comes_later_is_asked_again() {
    let (mut app, mut terminal, mut commands) = connected();
    app.rooms_received = false;
    save_with_reminder(&mut app, "$late", "!late:example.org", 99_999);
    app.perform(Action::OpenSaved);
    screen(&mut app, &mut terminal);
    app.saved_tick(TEXT_WAIT);
    assert!(fetches(&mut commands).is_empty());
    app.rooms_received = true;
    app.saved_tick(TEXT_WAIT);
    let asked = fetches(&mut commands);
    assert_eq!(asked.len(), 1);
    // The worker does not know the room (yet): not "left", and not for good.
    let mut unknown = text_of("$late", "", "");
    unknown.room_id = "!late:example.org".into();
    unknown.sender_id = None;
    unknown.text = SavedText::Unavailable;
    answer(&mut app, asked[0].0, vec![unknown.clone()]);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("could not be loaded"), "{text}");
    app.saved_tick(TEXT_WAIT);
    assert!(fetches(&mut commands).is_empty());
    // The room arrives as an invite first: still not joined, so not asked again yet.
    app.rooms
        .push(Room::new("!late:example.org", "Late", RoomKind::Invite));
    app.saved_rooms_arrived();
    app.saved_tick(TEXT_WAIT);
    assert!(fetches(&mut commands).is_empty());
    // The room is joined now: asked again, once.
    app.rooms.last_mut().unwrap().kind = RoomKind::Room;
    app.saved_rooms_arrived();
    app.saved_tick(TEXT_WAIT);
    let again = fetches(&mut commands);
    assert_eq!(again.len(), 1);
    assert_eq!(
        again[0].1,
        [("!late:example.org".to_owned(), "$late".to_owned())]
    );
    // Not to be had from a room that is there: that stands.
    answer(&mut app, again[0].0, vec![unknown]);
    app.saved_rooms_arrived();
    app.saved_tick(TEXT_WAIT);
    assert!(fetches(&mut commands).is_empty());
}

#[test]
fn a_reminder_of_a_room_that_is_gone_stays_due_when_going_there_fails() {
    let (mut app, _terminal, _commands) = connected();
    save_with_reminder(&mut app, "$gone", "!left:example.org", 10);
    later(&mut app, 60);
    app.saved_tick(TEXT_WAIT);
    app.click_due_reminder();
    assert!(
        toast(&app).contains("no longer available"),
        "{}",
        toast(&app)
    );
    assert_eq!(app.reminders_due(), 1);
    assert!(!app.bookmarks.store.items()[0].done);

    // An invited room refuses the jump too, and keeps the reminder due.
    app.rooms
        .push(Room::new("!left:example.org", "Invited", RoomKind::Invite));
    app.click_due_reminder();
    assert!(toast(&app).contains("Join this room"), "{}", toast(&app));
    assert_eq!(app.reminders_due(), 1);
    assert!(!app.bookmarks.store.items()[0].done);
}

#[test]
fn a_reminders_notification_sanitises_the_room_name() {
    let (mut app, _terminal, _commands) = with_reminder();
    app.rooms[0].name = "Garden\n\x1b[31mEvil\r\tRoom".to_owned();
    app.notification_preview = false;
    later(&mut app, 3600);
    app.saved_tick(TEXT_WAIT);
    assert_eq!(app.bookmarks.notices.len(), 1);
    let room = &app.bookmarks.notices[0].notice.room;
    assert!(
        !room.contains('\n') && !room.contains('\x1b') && !room.contains('\r'),
        "{room:?}"
    );
    assert!(room.contains("Garden") && room.contains("Room"), "{room:?}");
}

#[test]
fn a_reminder_for_an_unsaved_message_keeps_it_when_the_list_filled_meanwhile() {
    let (mut app, _terminal, _commands) = connected();
    app.perform(Action::RemindMe);
    assert!(form(&app).unsaved.is_some());
    for n in 0..crate::saved::MAX_SAVED {
        save_with_reminder(&mut app, &format!("$x{n}"), ROOM, 99_999);
    }
    app.on_event(key(KeyCode::Enter));
    assert!(form(&app).error.as_deref().unwrap().contains("full"));
    assert!(form(&app).unsaved.is_some());
    assert!(!app.bookmarks.store.contains(ROOM, "$e1"));
    // Room is made: the same form saves it now.
    app.bookmarks.store.remove(ROOM, "$x0");
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(
        app.bookmarks.store.get(ROOM, "$e1").unwrap().remind_at,
        Some(friday().timestamp().as_second() + 1200)
    );
}

#[test]
fn a_reminder_for_a_message_that_was_removed_meanwhile_says_so() {
    let (mut app, _terminal, _commands) = with_reminder();
    app.perform(Action::RemindMe);
    app.bookmarks.store.remove(ROOM, "$e1");
    app.on_event(key(KeyCode::Enter));
    assert!(form(&app).error.as_deref().unwrap().contains("not saved"));
}

#[test]
fn removing_a_message_whose_reminder_waits_asks_once() {
    let (mut app, mut terminal, _commands) = with_reminder();
    app.on_event(key(KeyCode::Char('b')));
    assert_eq!(saved_ids(&app), ["$e1"]);
    assert_eq!(toast(&app), "Again removes it and its reminder");
    app.on_event(key(KeyCode::Char('b')));
    assert!(saved_ids(&app).is_empty());

    // The same from the list. The question is for one message only.
    save_with_reminder(&mut app, "$e0", ROOM, 3600);
    save_with_reminder(&mut app, "$e2", ROOM, 3600);
    app.perform(Action::OpenSaved);
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Delete));
    assert_eq!(saved_ids(&app), ["$e2", "$e0"]);
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Delete));
    assert_eq!(saved_ids(&app), ["$e2", "$e0"]);
    app.on_event(key(KeyCode::Delete));
    assert_eq!(saved_ids(&app), ["$e2"]);
    // One that is due is not asked about.
    later(&mut app, 4000);
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Delete));
    assert!(saved_ids(&app).is_empty());
}

#[test]
fn that_question_can_be_read_whole_on_a_phone() {
    let (mut app, _, _commands) = with_reminder();
    app.key_bar = true;
    app.perform(Action::OpenSaved);
    app.on_event(key(KeyCode::Delete));
    assert_eq!(saved_ids(&app), ["$e1"]);
    for size in [(41, 40), (41, 23), (36, 30)] {
        let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
        find(
            &screen(&mut app, &mut terminal),
            "Again removes it and its reminder",
        );
    }
}

#[test]
fn a_click_between_the_marks_of_an_entry_does_nothing() {
    let (mut app, mut terminal, _commands) = connected();
    app.perform(Action::SaveForLater);
    app.timeline.selected = Some(2);
    app.perform(Action::OpenSaved);
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, " remove ");
    app.on_event(click(col - 1, row));
    assert!(matches!(popup(&app).stage, Stage::List));
    assert_eq!(saved_ids(&app), ["$e1"]);
    assert_eq!(app.timeline.selected, Some(2));
}

#[test]
fn the_popup_works_on_a_small_screen_and_scrolls() {
    let (mut app, _terminal, mut commands) = connected();
    for n in 0..30 {
        app.bookmarks
            .store
            .add(SavedItem {
                room_id: ROOM.into(),
                event_id: format!("$x{n}"),
                thread: None,
                saved_at: n,
                remind_at: None,
                done: false,
            })
            .unwrap();
    }
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    app.perform(Action::OpenSaved);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Enter go to"), "{text}");
    let first = fetches(&mut commands);
    assert_eq!(first[0].1.len(), FETCH_FIRST);
    app.on_event(key(KeyCode::End));
    screen(&mut app, &mut terminal);
    assert_eq!(popup(&app).place.selected, 29);
    assert!(popup(&app).place.scroll > 0);
    // The rows that came into view are asked about, and only those.
    app.saved_tick(TEXT_WAIT);
    let more: Vec<(String, String)> = fetches(&mut commands)
        .into_iter()
        .flat_map(|(_, items)| items)
        .collect();
    assert!(
        more.contains(&(ROOM.to_owned(), "$x0".to_owned())),
        "{more:?}"
    );
    assert!(more.len() < 30 - FETCH_FIRST, "{}", more.len());
    // The form fits too, with its hint.
    app.on_event(key(KeyCode::Char('r')));
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("in a week"), "{text}");
    assert!(text.contains("At"), "{text}");
}

#[test]
fn the_demo_saves_and_lists_without_a_worker() {
    let mut app = App::new(&Config::default(), std::path::PathBuf::new(), None);
    app.bookmarks.clock = Clock::Fixed(friday());
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    screen(&mut app, &mut terminal);
    app.focus = Pane::Timeline;
    let index = (0..app.messages().len())
        .rev()
        .find(|i| app.saved_key(*i).is_some() && !app.messages()[*i].body.is_empty())
        .expect("a message to save");
    app.timeline.selected = Some(index);
    app.perform(Action::SaveForLater);
    assert!(app.messages()[index].saved);
    app.timeline.selected = Some(0);
    app.perform(Action::OpenSaved);
    let details = popup(&app).details.clone();
    assert_eq!(details.len(), 1);
    assert_eq!(details[0].text, SavedText::Text);
    assert!(!details[0].snippet.is_empty());
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.timeline.selected, Some(index));
}
