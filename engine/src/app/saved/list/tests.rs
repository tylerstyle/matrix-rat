//! The popup with the list: what a row says, what its keys and clicks do, on a small screen too.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::action::{Action, Pane};
use crate::app::saved::TEXT_WAIT;
use crate::app::saved::tests::{
    ROOM, answer, click, connected, fetches, find, key, later, popup, saved_ids, screen, text_of,
    toast,
};
use crate::app::saved::texts::FETCH_FIRST;
use crate::config::Config;
use crate::saved::tests::friday;
use crate::saved::{Clock, SavedText};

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
