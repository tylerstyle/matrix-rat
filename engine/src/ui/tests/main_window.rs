//! The app's one screen without a window on it: a chat beside the room list, no chat open, one of
//! the two alone where it is narrow, and the room list put away. And which shape the pointer has
//! over its parts.

use super::*;

#[test]
fn main_screen() {
    let mut app = App::demo();
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn message_selected_and_reply() {
    let mut app = App::demo();
    app.perform(Action::SelectOlder);
    app.perform(Action::SelectOlder);
    app.perform(Action::Reply);
    app.composer.insert("Nice, congrats!\nSecond line");
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

#[test]
fn narrow_shows_one_pane() {
    let mut app = App::demo();
    insta::assert_snapshot!("narrow_chat", render(&mut app, 50, 20));
    app.perform(Action::Focus(Pane::Sidebar));
    insta::assert_snapshot!("narrow_rooms", render(&mut app, 50, 20));
}

/// The demo with no chat open, as after Esc in the composer.
fn closed_app() -> App {
    let mut app = App::demo();
    render(&mut app, 100, 30);
    app.perform(Action::Back);
    assert!(app.chat_closed());
    app
}

#[test]
fn no_chat_open() {
    let mut app = closed_app();
    insta::assert_snapshot!("no_chat_open", render(&mut app, 100, 30));
}

#[test]
fn no_chat_open_at_80x24() {
    let mut app = closed_app();
    insta::assert_snapshot!("no_chat_open_80x24", render(&mut app, 80, 24));
}

#[test]
fn no_chat_open_in_a_narrow_window() {
    // One pane at a time: the room list is the one there is.
    let mut app = closed_app();
    insta::assert_snapshot!("no_chat_open_narrow", render(&mut app, 50, 20));
}

#[test]
fn no_chat_open_in_a_low_or_tiny_window() {
    let mut app = closed_app();
    // Too low for the name: the keys alone, as many as fit.
    let low = render(&mut app, 100, 6);
    assert!(low.contains("open the selected room"), "{low}");
    assert!(!low.contains("all keys"), "{low}");
    // Nothing breaks in a window too small for anything.
    for (width, height) in [(61, 3), (60, 2), (64, 4), (20, 5), (1, 1)] {
        render(&mut app, width, height);
    }
}

#[test]
fn no_chat_open_names_the_keys_as_they_are_bound() {
    let mut app = closed_app();
    let screen = render(&mut app, 100, 30);
    for line in [
        " Enter  open the selected room",
        "Ctrl-K  find a room",
        "Ctrl-P  command palette",
        "    F1  all keys",
    ] {
        assert!(screen.contains(line), "{line:?} not in:\n{screen}");
    }
    // Other keys, and none at all for the help: its line is not shown.
    let config = crate::config::Config::parse(
        "[keys.global]\npalette = \"f9\"\nhelp = \"none\"\n\
         [keys.sidebar]\nsidebar_open = \"o\"\nhelp = \"none\"\n",
    )
    .unwrap();
    app.keymap = crate::keymap::Keymap::from_config(&config).0;
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("     o  open the selected room"),
        "{screen}"
    );
    assert!(screen.contains("    F9  command palette"), "{screen}");
    assert!(!screen.contains("all keys"), "{screen}");
}

#[test]
fn the_room_list_can_be_put_away_in_a_wide_window() {
    let mut app = App::demo();
    let wide = render(&mut app, 100, 20);
    assert!(wide.contains("1 Rooms") && wide.contains("2 #"));
    // Put away: the chat has the whole width.
    app.perform(Action::ToggleSidebar);
    let chat = render(&mut app, 100, 20);
    assert!(!chat.contains("1 Rooms") && chat.contains("2 #"), "{chat}");
    // Going to the list shows it in the chat's place; opening a room brings the
    // chat back.
    app.perform(Action::Focus(Pane::Sidebar));
    let rooms = render(&mut app, 100, 20);
    assert!(
        rooms.contains("1 Rooms") && !rooms.contains("2 #"),
        "{rooms}"
    );
    app.perform(Action::Focus(Pane::Composer));
    assert!(!render(&mut app, 100, 20).contains("1 Rooms"));
    // Put away while the list has the focus: the focus goes to the composer.
    app.perform(Action::ToggleSidebar);
    app.perform(Action::Focus(Pane::Sidebar));
    app.perform(Action::ToggleSidebar);
    assert_eq!(app.focus, Pane::Composer);
    app.perform(Action::ToggleSidebar);
    assert!(render(&mut app, 100, 20).contains("1 Rooms"));
}

#[test]
fn cursor_kind_at_reports_default_pointer_text_and_col_resize() {
    use super::hit::{self, HitId};
    use crate::app::CursorHint;
    use ratatui::layout::Rect;

    let mut app = App::demo();
    let _ = render(&mut app, 120, 36);

    let room = app.hits.rect_of(HitId::Room(0)).unwrap();
    assert_eq!(app.cursor_kind_at(room.x, room.y), CursorHint::Pointer);

    let split = app.hits.rect_of(HitId::Splitter).unwrap();
    assert_eq!(
        app.cursor_kind_at(split.x, split.y + 1),
        CursorHint::ColResize
    );

    let composer = app.hits.rect_of(HitId::ComposerText).unwrap();
    assert_eq!(app.cursor_kind_at(composer.x, composer.y), CursorHint::Text);
    let composer_box = app.hits.rect_of(HitId::Pane(Pane::Composer)).unwrap();
    assert_eq!(
        app.cursor_kind_at(composer_box.x, composer_box.y),
        CursorHint::Text
    );

    let filter = app.hits.rect_of(HitId::RoomFilter).unwrap();
    assert_eq!(app.cursor_kind_at(filter.x, filter.y), CursorHint::Text);

    let timeline = app.hits.rect_of(HitId::Pane(Pane::Timeline)).unwrap();
    let mut found_default = false;
    'scan: for y in timeline.y..timeline.bottom() {
        for x in timeline.x..timeline.right() {
            if matches!(
                app.hits.at(x, y),
                Some(HitId::Pane(Pane::Timeline) | HitId::Message(_))
            ) {
                assert_eq!(app.cursor_kind_at(x, y), CursorHint::Default);
                found_default = true;
                break 'scan;
            }
        }
    }
    assert!(found_default, "expected a bare timeline cell");

    // Out-of-bounds cell defaults cleanly.
    assert_eq!(app.cursor_kind_at(999, 999), CursorHint::Default);

    // Backdrop and Overlay remain Default while Link / Button / InputLabel are Pointer.
    app.hits.clear();
    app.hits.add(Rect::new(0, 0, 10, 10), HitId::Backdrop);
    assert_eq!(app.cursor_kind_at(1, 1), CursorHint::Default);
    app.hits.add(Rect::new(2, 2, 4, 1), HitId::Overlay);
    assert_eq!(app.cursor_kind_at(2, 2), CursorHint::Default);
    app.hits.add(Rect::new(3, 3, 2, 1), HitId::SavedGap);
    assert_eq!(app.cursor_kind_at(3, 3), CursorHint::Default);
    app.hits.add(Rect::new(4, 4, 3, 1), HitId::Link(0, 0));
    assert_eq!(app.cursor_kind_at(4, 4), CursorHint::Pointer);
    app.hits.add(Rect::new(5, 5, 3, 1), HitId::Reaction(0, 0));
    assert_eq!(app.cursor_kind_at(5, 5), CursorHint::Pointer);
    app.hits.add(
        Rect::new(6, 6, 3, 1),
        HitId::Input(hit::InputTarget::SearchQuery),
    );
    assert_eq!(app.cursor_kind_at(6, 6), CursorHint::Text);
    app.hits.add(
        Rect::new(7, 7, 3, 1),
        HitId::InputLabel(hit::InputTarget::SearchQuery),
    );
    assert_eq!(app.cursor_kind_at(7, 7), CursorHint::Pointer);

    // The label of a login field can be clicked, but not while the login runs.
    app.modal = Some(crate::modal::Modal::Login(crate::modal::LoginForm::new(
        None,
    )));
    render(&mut app, 80, 24);
    let label = HitId::InputLabel(hit::InputTarget::Login(2));
    let label = app.hits.rect_of(label).expect("the password's label");
    assert_eq!(app.cursor_kind_at(label.x, label.y), CursorHint::Pointer);
    assert!(app.is_text_hit(label.x, label.y));
    if let Some(crate::modal::Modal::Login(form)) = &mut app.modal {
        form.busy = Some("Logging in…".to_owned());
    }
    render(&mut app, 80, 24);
    assert_eq!(app.cursor_kind_at(label.x, label.y), CursorHint::Default);
    assert!(!app.is_text_hit(label.x, label.y), "it takes nothing now");
}
