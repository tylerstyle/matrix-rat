use crate::action::{Action, Pane};
use crate::app::App;
use crate::platform::Platform;

/// Whether the message box asks for a phone's keyboard, which then opens or stays.
fn wants_keyboard(app: &App) -> bool {
    app.text_focus().is_some_and(|focus| focus.auto_focus())
}

/// The demo with the room `name` open, as a tap on it leaves it, and a message selected.
fn in_room(name: &str, selected: usize) -> App {
    let mut app = App::demo();
    open(&mut app, name);
    app.timeline.selected = Some(selected);
    app
}

fn open(app: &mut App, name: &str) {
    let at = app.rooms.iter().position(|room| room.name == name);
    app.open_room(at.unwrap());
}

#[test]
fn an_opened_room_gives_the_box_the_keys_and_asks_for_no_keyboard() {
    let mut app = in_room("rust", 3);
    assert_eq!(app.focus, Pane::Composer);
    assert!(!wants_keyboard(&app));

    // Also not while the user wrote in the one before, or in this very room.
    for name in ["design", "design"] {
        app.on_field_focus(true);
        assert!(wants_keyboard(&app));
        open(&mut app, name);
        assert_eq!(app.focus, Pane::Composer);
        assert!(!wants_keyboard(&app));
    }
}

#[test]
fn what_is_begun_to_be_written_asks_for_the_keyboard() {
    for (action, selected) in [
        (Action::Edit, 5),
        (Action::Reply, 3),
        // Nobody has answered there.
        (Action::OpenThread, 3),
        (Action::SendNotice, 3),
    ] {
        let mut app = in_room("rust", selected);
        app.perform(action);
        assert_eq!(app.focus, Pane::Composer);
        assert!(wants_keyboard(&app), "{action:?}");
    }
    // A thread with answers is opened to be read.
    let mut app = in_room("matrix-rat", 0);
    app.perform(Action::OpenThread);
    assert!(app.thread_open());
    assert!(!wants_keyboard(&app));
    app.on_field_focus(true);
    app.perform(Action::CloseThread);
    assert!(!app.thread_open());
    assert!(!wants_keyboard(&app));
}

#[test]
fn the_shells_field_says_when_the_user_writes_and_when_no_more() {
    let mut app = in_room("rust", 3);
    app.on_field_focus(true);
    assert!(wants_keyboard(&app));
    app.on_field_focus(false);
    assert!(!wants_keyboard(&app));

    // The field of a window over the box has the focus: that says nothing about the box.
    app.perform(Action::OpenPalette);
    app.on_field_focus(true);
    app.modal = None;
    assert!(!wants_keyboard(&app));
    app.on_field_focus(true);
    app.perform(Action::OpenPalette);
    app.on_field_focus(true);
    app.modal = None;
    assert!(wants_keyboard(&app));

    // An answer of a poll is among the messages.
    app.on_field_focus(true);
    app.click_timeline_poll_answer(0, 0);
    assert!(!wants_keyboard(&app));
    app.perform(Action::Focus(Pane::Composer));
    app.on_field_focus(true);

    // The messages have the keys: what the field shows then is not written in.
    app.perform(Action::Focus(Pane::Timeline));
    app.perform(Action::Focus(Pane::Composer));
    assert!(!wants_keyboard(&app));
}

#[test]
fn choosing_a_file_in_the_browser_and_the_end_of_a_session_end_the_writing() {
    let mut app = in_room("rust", 3);
    app.set_platform(Platform::Browser);
    app.on_field_focus(true);
    app.perform(Action::Attach);
    assert!(!wants_keyboard(&app));

    app.on_field_focus(true);
    app.reset_session();
    assert!(!app.writing);
}
