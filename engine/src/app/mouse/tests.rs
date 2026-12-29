use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::WHEEL_LINES;
use crate::action::Pane;
use crate::app::App;
use crate::app::composer::ComposeMode;
use crate::app::tests::{alt_up, click, drawn, find, key, mouse, redraw, type_text};
use crate::input::{InputEvent, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::modal::Modal;
use crate::ui::SIDEBAR_MIN;

#[test]
fn clicking_a_room_opens_it_and_focuses_the_composer() {
    let (mut app, terminal) = drawn();
    let (col, row) = find(&terminal, "design");
    assert_eq!(app.rooms[4].unread, 5);
    app.on_event(click(col, row));
    assert_eq!(app.rooms[app.active].name, "design");
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.rooms[4].unread, 0);
}

#[test]
fn clicking_panes_moves_focus() {
    let (mut app, terminal) = drawn();
    let (col, row) = find(&terminal, "Favourites");
    app.on_event(click(col, row));
    assert_eq!(app.focus, Pane::Sidebar);
    let (col, row) = find(&terminal, "Has anyone tried");
    app.on_event(click(col, row));
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(0));
    let (col, row) = find(&terminal, "Type a message");
    app.on_event(click(col, row));
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.timeline.selected, None);
}

#[test]
fn status_hints_are_clickable() {
    let (mut app, mut terminal) = drawn();
    app.on_event(alt_up());
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "reply");
    app.on_event(click(col, row));
    assert!(matches!(app.compose_mode, ComposeMode::Reply(_)));
    assert_eq!(app.focus, Pane::Composer);
}

#[test]
fn narrow_mode_has_a_rooms_button() {
    let mut app = App::demo();
    let mut terminal = Terminal::new(TestBackend::new(50, 20)).unwrap();
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "rooms");
    app.on_event(click(col, row));
    assert_eq!(app.focus, Pane::Sidebar);
}

#[test]
fn wheel_scrolls_the_pane_under_the_pointer_without_focusing_it() {
    let (mut app, mut terminal) = drawn();
    let (col, row) = find(&terminal, "Has anyone tried");
    app.on_event(mouse(MouseEventKind::ScrollUp, col, row));
    assert_eq!(app.timeline.scroll, WHEEL_LINES);
    assert_eq!(app.focus, Pane::Composer);
    // Drawing clamps the scroll to what exists.
    redraw(&mut app, &mut terminal);
    assert_eq!(app.timeline.scroll, 0);
}

#[test]
fn dragging_the_splitter_resizes_the_sidebar() {
    let (mut app, mut terminal) = drawn();
    let edge = app.sidebar.width - 1;
    app.on_event(click(edge, 5));
    app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 34, 5));
    assert_eq!(app.sidebar.width, 35);
    app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 2, 5));
    assert_eq!(app.sidebar.width, SIDEBAR_MIN);
    app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 99, 5));
    assert_eq!(app.sidebar.width, 50);
    app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), 99, 5));
    app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), 20, 5));
    assert_eq!(app.sidebar.width, 50);
    redraw(&mut app, &mut terminal);
}

#[test]
fn clicking_a_reaction_toggles_it() {
    let (mut app, terminal) = drawn();
    let (col, row) = find(&terminal, "👍 2");
    app.on_event(click(col, row));
    let reaction = &app.rooms[0].messages[1].reactions[0];
    assert_eq!((reaction.count, reaction.own), (3, true));
}

#[test]
fn clicking_in_the_draft_places_the_cursor() {
    let (mut app, mut terminal) = drawn();
    type_text(&mut app, "hello world");
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "hello world");
    app.on_event(click(col + 5, row));
    type_text(&mut app, ",");
    assert_eq!(app.composer.text(), "hello, world");
}

#[test]
fn help_closes_on_backdrop_click_only() {
    let (mut app, mut terminal) = drawn();
    app.on_event(key(KeyCode::F(1)));
    redraw(&mut app, &mut terminal);
    app.on_event(click(50, 15));
    assert!(app.help_open);
    app.on_event(click(0, 0));
    assert!(!app.help_open);
}

#[test]
fn input_scroll_moves_timeline_and_sidebar_one_to_one_while_mouse_wheel_stays_three() {
    let mut app = App::demo();
    // Lay out a desktop screen so hit rects for Sidebar and Timeline are populated.
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let tl_col = app.sidebar.width + 5;
    let sb_col = 2;
    let row = 5;
    assert_eq!(app.scroll_pane_key(sb_col, row), 1);
    assert_eq!(app.scroll_pane_key(tl_col, row), 2);

    // InputEvent::Scroll moves the timeline 1:1 (exact signed lines).
    app.timeline.scroll = 0;
    app.on_event(InputEvent::Scroll {
        column: tl_col,
        row,
        lines: -1,
    });
    assert_eq!(app.timeline.scroll, 1);
    app.on_event(InputEvent::Scroll {
        column: tl_col,
        row,
        lines: -5,
    });
    assert_eq!(app.timeline.scroll, 6);
    app.on_event(InputEvent::Scroll {
        column: tl_col,
        row,
        lines: 2,
    });
    assert_eq!(app.timeline.scroll, 4);

    // InputEvent::Scroll moves the sidebar 1:1 as well.
    app.sidebar.scroll = 0;
    app.on_event(InputEvent::Scroll {
        column: sb_col,
        row,
        lines: 3,
    });
    assert_eq!(app.sidebar.scroll, 3);
    app.on_event(InputEvent::Scroll {
        column: sb_col,
        row,
        lines: -1,
    });
    assert_eq!(app.sidebar.scroll, 2);

    // Native terminal MouseEventKind::ScrollUp still moves WHEEL_LINES (3).
    app.timeline.scroll = 0;
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: tl_col,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.timeline.scroll, WHEEL_LINES);

    // Unified `scroll_at` scrolls popups (e.g. command palette) for both inputs.
    app.open_palette();
    let palette_scroll = |app: &App| -> usize {
        match &app.modal {
            Some(Modal::Palette(p)) => p.place.scroll,
            _ => panic!("expected Palette modal"),
        }
    };
    assert_eq!(palette_scroll(&app), 0);
    app.on_event(InputEvent::Scroll {
        column: tl_col,
        row,
        lines: 1,
    });
    assert_eq!(palette_scroll(&app), 1);
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: tl_col,
        row,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(palette_scroll(&app), 3);
}
