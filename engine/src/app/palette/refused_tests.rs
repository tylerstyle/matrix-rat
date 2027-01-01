//! What the palette says of an entry that cannot be done now.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use super::*;
use crate::app::ComposeMode;
use crate::app::inventory::words_in_the_window;
use crate::app::tests::toast_text;
use crate::input::{InputEvent, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use crate::platform::Platform;
use crate::ui::hit::HitId;

type Screen = Terminal<TestBackend>;
type Situation = (&'static str, fn(&mut App));

const SITUATIONS: [Situation; 5] = [
    ("writing", |_| {}),
    ("a message is selected", |app| {
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(app.messages().len() - 1);
    }),
    ("a message is being edited", |app| {
        app.perform(Action::EditLast);
        assert!(matches!(app.compose_mode, ComposeMode::Edit(_)));
    }),
    ("no chat is open", |app| app.perform(Action::CloseChat)),
    ("an invitation is open", |app| {
        let open = app.active;
        app.rooms[open].kind = RoomKind::Invite;
        app.rooms[open].name = "Rats of the northern harbour (and their friends)".to_owned();
    }),
];

fn press(app: &mut App, code: KeyCode) {
    app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

fn click(app: &mut App, at: Rect) {
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: at.x + at.width / 2,
        row: at.y,
        modifiers: KeyModifiers::NONE,
    }));
}

fn draw(app: &mut App, screen: &mut Screen) -> String {
    screen.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    words_in_the_window(app, screen)
}

/// As the arrow keys do it.
fn go_to(app: &mut App, screen: &mut Screen, row: usize) {
    palette(app).place.select(row);
    app.rows_after_input();
    draw(app, screen);
}

fn palette(app: &mut App) -> &mut Palette {
    match &mut app.modal {
        Some(Modal::Palette(palette)) => palette,
        other => panic!("the palette is not open any more: {other:?}"),
    }
}

/// The row of `action` with nothing typed.
fn row_of(app: &mut App, action: Action) -> usize {
    let palette = palette(app);
    let of_it = |at: &usize| palette.entries[*at].target == Target::Action(action);
    palette
        .filtered
        .iter()
        .position(of_it)
        .expect("it is listed")
}

fn in_one_line(words: &str) -> String {
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Nothing at all happened on Enter, nor on a click.
#[test]
fn every_grey_entry_says_why_when_it_is_chosen_and_the_palette_stays_open() {
    for (width, height, phone) in [(41, 23, true), (80, 24, false)] {
        for (situation, arrange) in SITUATIONS {
            let mut app = App::demo();
            if phone {
                app.set_platform(Platform::Browser);
                app.set_key_bar(true);
            }
            let mut screen = Terminal::new(TestBackend::new(width, height)).unwrap();
            screen
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            arrange(&mut app);
            app.perform(Action::OpenPalette);
            let entries = palette(&mut app).filtered.len();
            let grey = |app: &mut App, row| !palette(app).entry_at(row).unwrap().enabled;
            let rows: Vec<usize> = (0..entries).filter(|row| grey(&mut app, *row)).collect();
            assert!(rows.len() > 5, "{situation}: {} are grey", rows.len());
            for row in rows {
                let title = palette(&mut app).entry_at(row).unwrap().title.clone();
                let at = format!("{width}x{height}, {situation}, {title}");
                for clicked in [false, true] {
                    // Another entry is selected: nothing is said of this one any more.
                    go_to(&mut app, &mut screen, 0);
                    go_to(&mut app, &mut screen, row);
                    assert!(palette(&mut app).refusal().is_none(), "{at}");
                    let place = app.hits.rect_of(HitId::Palette(row));
                    let place = place.expect("it is in view");
                    if clicked {
                        palette(&mut app).place.select(0);
                        click(&mut app, place);
                    } else {
                        press(&mut app, KeyCode::Enter);
                    }
                    let why = palette(&mut app).refusal();
                    let why = in_one_line(why.unwrap_or_else(|| panic!("nothing is said: {at}")));
                    let (called, reason) = why.rsplit_once(": ").expect("the title, and why");
                    assert!(
                        title.starts_with(called.split(" (").next().unwrap()),
                        "{at}: {why}"
                    );
                    assert!(!called.contains(reason), "said twice: {why}");
                    let shown = draw(&mut app, &mut screen);
                    assert!(shown.contains(&why), "{at}: {why:?} is not whole: {shown}");
                    // It is still in view, above what is said of it.
                    assert!(app.hits.rect_of(HitId::Palette(row)).is_some(), "{at}");
                    // And a second click in the same place meets no other entry.
                    let there = app.hits.at(place.x, place.y);
                    let is_entry = matches!(there, Some(HitId::Palette(_)));
                    assert!(!is_entry || there == Some(HitId::Palette(row)), "{at}");
                    assert!(toast_text(&app).is_none(), "{at}");
                }
            }
        }
    }
}

#[test]
fn a_grey_entry_is_told_in_plain_words() {
    let said = |arrange: fn(&mut App), action| {
        let mut app = App::demo();
        arrange(&mut app);
        app.perform(Action::OpenPalette);
        let row = row_of(&mut app, action);
        app.run_palette_at(row);
        palette(&mut app).refusal().map(str::to_owned)
    };
    for (situation, action, words) in [
        (
            0,
            Action::Reply,
            "Reply to selected message: select a message first",
        ),
        (
            1,
            Action::RetryDecryption,
            "Try decrypting again: this message is not waiting for its key",
        ),
        (
            2,
            Action::Attach,
            "Attach a file: finish or cancel the edit first",
        ),
        (3, Action::Search, "Find in this room: no chat is open"),
        // (Also where the title names what is missing: with it, the demo could not do it either.)
        (
            0,
            Action::CatchUp,
            "Catch up on unread messages: the demo has no account to do this with",
        ),
    ] {
        let (name, arrange) = SITUATIONS[situation];
        assert_eq!(said(arrange, action).as_deref(), Some(words), "{name}");
    }
}

#[test]
fn what_is_said_of_a_grey_entry_goes_with_the_next_key() {
    for next in [KeyCode::Down, KeyCode::Char('x')] {
        let mut app = App::demo();
        app.perform(Action::OpenPalette);
        let row = row_of(&mut app, Action::Reply);
        app.run_palette_at(row);
        assert!(palette(&mut app).refusal().is_some());
        press(&mut app, next);
        assert!(palette(&mut app).refusal().is_none(), "{next:?}");
        // Nor does it come back with the entry, also when nothing was drawn between the two keys.
        press(&mut app, KeyCode::Up);
        if next == KeyCode::Down {
            assert_eq!(palette(&mut app).place.selected, row);
        }
        assert!(palette(&mut app).refusal().is_none(), "{next:?}, then Up");
    }
}

/// The palette let go of the message that it was opened for, although it stayed open: what was
/// chosen next was told that the message is gone.
#[test]
fn after_a_grey_entry_the_next_one_still_has_the_message() {
    let mut app = App::demo();
    app.focus = Pane::Timeline;
    let selected = app.messages().len() - 1;
    app.timeline.selected = Some(selected);
    app.perform(Action::OpenPalette);
    let grey = row_of(&mut app, Action::RetryDecryption);
    app.run_palette_at(grey);
    let reply = row_of(&mut app, Action::Reply);
    app.run_palette_at(reply);
    assert!(app.modal.is_none());
    assert_eq!(toast_text(&app), None);
    assert!(matches!(app.compose_mode, ComposeMode::Reply(_)));
}

#[test]
fn the_debug_output_does_not_hold_what_is_said_of_a_grey_entry() {
    let mut app = App::demo();
    SITUATIONS[4].1(&mut app);
    app.perform(Action::OpenPalette);
    let row = row_of(&mut app, Action::InviteUser);
    app.run_palette_at(row);
    let said = palette(&mut app).refusal().expect("it is grey");
    assert!(said.contains("Rats"), "{said}");
    let printed = format!("{:?}", palette(&mut app));
    assert!(!printed.contains("Rats"), "{printed}");
}
