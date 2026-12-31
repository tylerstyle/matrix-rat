//! The form for a reminder: the fixed choices, a typed time, and a message that is not saved (any
//! more).

use super::*;
use crate::action::Action;
use crate::app::saved::tests::{
    ROOM, click, connected, find, form, key, popup, save_with_reminder, saved_ids, screen, toast,
    type_text, with_reminder,
};
use crate::input::{InputEvent, KeyCode};
use crate::saved::tests::friday;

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
