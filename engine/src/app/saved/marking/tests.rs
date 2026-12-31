//! Saving a message and taking it off, by key, from the menu and from the palette, and the mark it
//! has.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::app::saved::tests::{
    ROOM, connected, find, key, later, message, save_with_reminder, saved_ids, screen, toast,
    with_reminder,
};
use crate::input::KeyCode;
use crate::modal::Modal;
use crate::saved::tests::friday;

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
