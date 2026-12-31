//! Mouse and keys while a menu is open: what closes it, what moves in it, and what must do nothing.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::action::Action;
use crate::app::menu::tests::{
    DELETE, alt_up, demo, find, key, labels, left, open_menu, right, right_click, screen,
};
use crate::app::question::About;
use crate::input::InputEvent;
use crate::keymap::Context;

#[test]
fn a_click_elsewhere_closes_it_and_does_nothing_else() {
    let (mut app, mut terminal) = demo();
    let text = right_click(&mut app, &mut terminal, "Good to know, thanks.");
    let active = app.active;
    // On a room: the room is not opened.
    let (column, row) = find(&text, "design");
    app.on_event(left(column, row));
    assert!(app.modal.is_none());
    assert_eq!(app.active, active);
    // On its own border: it stays.
    right_click(&mut app, &mut terminal, "Good to know, thanks.");
    let (rect, _) = open_menu(&app).place(app.screen).unwrap();
    app.on_event(left(rect.x, rect.y));
    assert!(app.modal.is_some());
    // A right click on nothing in particular closes it.
    app.on_event(right(99, 29));
    assert!(app.modal.is_none());
    // Nothing opens on empty space, on system lines, or behind another popup.
    app.on_event(right(99, 29));
    assert!(app.modal.is_none());
    app.perform(Action::OpenSettings);
    screen(&mut app, &mut terminal);
    app.on_event(right(50, 15));
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
}

fn mouse_event(kind: MouseEventKind, column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn the_bound_key_closes_it_the_wheel_scrolls_it_and_moving_selects() {
    // Rebound: the new key opens and closes; the old one is just a letter.
    let (mut app, mut terminal) = demo();
    let (code, mods) = crate::keymap::parse_key(Context::Timeline, "x").unwrap();
    app.keymap
        .apply_rebind(Context::Timeline, Action::ContextMenu, code, mods);
    app.on_event(alt_up());
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char('m')));
    assert!(app.modal.is_none());
    app.on_event(key(KeyCode::Char('x')));
    assert!(app.modal.is_some());
    app.on_event(key(KeyCode::Char('m')));
    assert!(app.modal.is_some());
    app.on_event(key(KeyCode::Char('x')));
    assert!(app.modal.is_none());

    // A menu taller than the window: the wheel walks through it, without
    // going round and without scrolling the messages behind it.
    let mut terminal = Terminal::new(TestBackend::new(60, 6)).unwrap();
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Up));
    screen(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Char('x')));
    let count = open_menu(&app).items.len();
    let (rect, first) = open_menu(&app).place(app.screen).unwrap();
    assert!((rect.height as usize) < count + 2 && first == 0);
    let scroll = app.timeline.scroll;
    app.on_event(mouse_event(MouseEventKind::ScrollUp, 5, 2));
    assert_eq!(open_menu(&app).selected, 0);
    for _ in 0..count + 3 {
        app.on_event(mouse_event(MouseEventKind::ScrollDown, 5, 2));
    }
    assert_eq!(open_menu(&app).selected, count - 1);
    assert_eq!(app.timeline.scroll, scroll);
    let text = screen(&mut app, &mut terminal);
    let (rect, first) = open_menu(&app).place(app.screen).unwrap();
    assert!(first > 0);
    // What is shown now can be clicked: Delete, above the last entry, gets armed.
    let mut entries = labels(&app);
    assert_eq!(entries.pop().unwrap(), "Delete with a reason…");
    assert_eq!(entries.pop().unwrap(), "Delete");
    assert!(text.contains("│ Delete "), "{text}");
    app.on_event(left(rect.x + 2, rect.bottom() - 3));
    assert_eq!(app.window_asks(), Some(About::Entry(DELETE)));
    // Moving the pointer over another entry or outside the menu changes nothing.
    app.dirty = false;
    app.on_event(mouse_event(MouseEventKind::Moved, rect.x + 2, rect.y + 1));
    assert_eq!(open_menu(&app).selected, count - 2);
    assert_eq!(app.window_asks(), Some(About::Entry(DELETE)));
    assert!(!app.dirty);
    app.on_event(mouse_event(MouseEventKind::Moved, 0, 0));
    assert!(!app.dirty);
    // A right click on the menu itself only closes it.
    app.on_event(right(rect.x + 2, rect.y + 1));
    assert!(app.modal.is_none());
}

#[test]
fn mouse_moved_changes_nothing_with_or_without_open_menu() {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let before = terminal.backend().buffer().clone();

    // Sweep across sidebar, timeline messages, composer, and status line without a menu.
    for (col, row) in [(5, 4), (40, 10), (40, 26), (10, 29)] {
        app.dirty = false;
        app.on_event(mouse_event(MouseEventKind::Moved, col, row));
        assert!(!app.dirty, "Moved at ({col}, {row}) should not dirty");
    }
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(*terminal.backend().buffer(), before);

    // Open a context menu on a message; moving over its items or outside does nothing.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Char('m')));
    assert!(app.menu_open());
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let menu_before = terminal.backend().buffer().clone();
    let selected_before = open_menu(&app).selected;
    let (rect, _) = open_menu(&app).place(app.screen).unwrap();
    for (col, row) in [
        (rect.x + 2, rect.y + 1),
        (rect.x + 2, rect.y + 2),
        (rect.x + 2, rect.bottom().saturating_sub(2)),
        (0, 0),
    ] {
        app.dirty = false;
        app.on_event(mouse_event(MouseEventKind::Moved, col, row));
        assert!(
            !app.dirty,
            "Moved with menu at ({col}, {row}) should not dirty"
        );
        assert_eq!(open_menu(&app).selected, selected_before);
    }
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(*terminal.backend().buffer(), menu_before);

    // Clicking a menu item still runs it (Reply starts reply mode and closes the menu).
    app.on_event(left(rect.x + 2, rect.y + 1));
    assert!(!app.menu_open());
}
