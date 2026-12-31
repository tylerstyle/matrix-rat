//! The buttons for a transcript or a translation on a message: where they are drawn, and what a
//! click does.

use super::*;
use crate::input::{MouseButton, MouseEvent, MouseEventKind};
use crate::ui::hit::HitId;

/// A one-row message with "(edited)" after its text still has its button there (the
/// blank in front of the remark is not a read marker's); with a read marker at the
/// row's end, the button stays to the left of it.
#[test]
fn a_remark_after_a_one_row_message_leaves_room_for_its_button() {
    use crate::model::{ReadBy, Reader};
    let dir = Dir::new("notes-remark");
    let mut edited = text("e", "Guten Morgen");
    edited.edited = true;
    let (mut app, _commands) = app_with(vec![edited], &dir, true);
    select(&mut app, 0);
    let row = |shown: &str| {
        shown
            .lines()
            .find(|line| line.contains("Guten Morgen"))
            .map(str::to_owned)
            .unwrap_or_else(|| panic!("{shown}"))
    };
    let shown = screen(&mut app, 100, 30);
    let edited = row(&shown);
    assert!(
        edited.contains("Guten Morgen (edited)") && edited.contains(" translate "),
        "{shown}"
    );

    app.rooms[0].messages[0].read_by = ReadBy {
        readers: vec![Reader {
            name: "carol".into(),
            ..Reader::default()
        }],
        total: 1,
    };
    app.timeline_rev += 1;
    let shown = screen(&mut app, 100, 30);
    let marked = row(&shown);
    let (button, tick) = (marked.find(" translate "), marked.find("✓ carol"));
    assert!(
        button.is_some() && tick.is_some() && button < tick,
        "{shown}"
    );
    // Two blanks between them, as between a row's text and its marker.
    assert!(marked.contains(" translate   ✓ carol"), "{shown}");
}

/// A message that is a code block has its button on the block's first row, to the
/// left of "copy" and two blanks from it: nothing is painted over the label.
#[test]
fn a_button_on_a_code_blocks_row_stays_left_of_copy() {
    let dir = Dir::new("notes-copy");
    let mut code = text("c", "Guten Morgen");
    code.html = Some("<pre><code>Guten Morgen\n</code></pre>".into());
    let (mut app, _commands) = app_with(vec![code], &dir, true);
    select(&mut app, 0);
    let shown = screen(&mut app, 100, 30);
    let row = shown
        .lines()
        .find(|line| line.contains("Guten Morgen"))
        .unwrap_or_else(|| panic!("{shown}"));
    let (button, copy) = (row.find(" translate "), row.find("copy"));
    assert!(
        button.is_some() && copy.is_some() && button < copy,
        "{shown}"
    );
    assert!(row.contains(" translate   copy"), "{shown}");
}

#[test]
fn the_buttons_on_a_message_do_what_the_keys_do() {
    let dir = Dir::new("notes-buttons");
    let (mut app, mut commands) = app_with(
        vec![text("t", "Guten Morgen"), voice("v1"), text("u", "zwei")],
        &dir,
        true,
    );
    // Nothing selected: the voice message has its button, the texts have none.
    app.timeline.selected = None;
    app.focus = Pane::Composer;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let shown = format!("{}", terminal.backend());
    assert_eq!(shown.matches(" transcribe ").count(), 1, "{shown}");
    assert!(!shown.contains(" translate "), "{shown}");
    let spot = |app: &App, kind| {
        (0..30u16)
            .flat_map(|row| (0..100u16).map(move |column| (column, row)))
            .find(|(column, row)| {
                matches!(app.hits.at(*column, *row), Some(HitId::NoteButton(_, k)) if k == kind)
            })
    };
    let click = |app: &mut App, (column, row): (u16, u16)| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    };
    let at = spot(&app, NoteKind::Transcript).expect("a button on the voice message");
    assert_eq!(spot(&app, NoteKind::Translation), None);
    click(&mut app, at);
    assert_eq!(asked(&mut commands), ["FetchSpeech(run 1)"]);
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(app.focus, Pane::Timeline);

    // A selected text message has the button that translates.
    select(&mut app, 0);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let shown = format!("{}", terminal.backend());
    assert!(shown.contains(" translate "), "{shown}");
    // The voice message's now stops.
    assert!(shown.contains(" stop "), "{shown}");
    let at = spot(&app, NoteKind::Translation).expect("a button on the selected text");
    click(&mut app, at);
    assert_eq!(app.take_note_starts().len(), 1);
    assert_eq!(
        note(&app, "$t", NoteKind::Translation),
        Some(NoteState::Running)
    );
}

#[test]
fn a_button_stays_where_it_is_when_its_message_is_selected() {
    let dir = Dir::new("notes-select-pos");
    let mut captioned = voice("v1");
    captioned.body.push_str("\nhör mal");
    let (mut app, mut commands) = app_with(vec![text("t", "eins"), captioned], &dir, true);
    app.timeline.selected = None;
    app.focus = Pane::Composer;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let spots = |app: &App, kind: NoteKind| -> Vec<(u16, u16)> {
        (0..30u16)
            .flat_map(|row| (0..100u16).map(move |column| (column, row)))
            .filter(|(column, row)| {
                matches!(app.hits.at(*column, *row), Some(HitId::NoteButton(_, k)) if k == kind)
            })
            .collect()
    };
    let mouse = |app: &mut App, kind: MouseEventKind, (column, row): (u16, u16)| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    };
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    // Unselected: the button that transcribes, and no other.
    let before = spots(&app, NoteKind::Transcript);
    assert_eq!(before.len(), " transcribe ".len());
    assert!(spots(&app, NoteKind::Translation).is_empty());

    // Moving the mouse onto it does nothing.
    app.dirty = false;
    mouse(&mut app, MouseEventKind::Moved, before[0]);
    assert!(!app.dirty);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(spots(&app, NoteKind::Transcript), before);
    assert!(spots(&app, NoteKind::Translation).is_empty());

    // Selecting the message adds the translate button to the left; the transcribe
    // button stays in the same place.
    select(&mut app, 1);
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    assert_eq!(spots(&app, NoteKind::Transcript), before);
    let other = spots(&app, NoteKind::Translation);
    assert!(!other.is_empty(), "the caption can be translated");
    assert!(
        other
            .iter()
            .all(|(column, row)| *row == before[0].1 && *column < before[0].0)
    );

    // The click does what the button under it said: nothing is translated.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), before[0]);
    assert_eq!(asked(&mut commands), ["FetchSpeech(run 1)"]);
    assert!(app.take_note_starts().is_empty());
    assert_eq!(note(&app, "$v1", NoteKind::Translation), None);
}

#[test]
fn a_message_with_a_read_marker_on_its_only_row_has_its_button_too() {
    let dir = Dir::new("notes-marker");
    let mut read = text("t", "Guten Morgen");
    read.read_by = crate::model::ReadBy {
        readers: vec![crate::model::Reader {
            name: "Carol".into(),
            time: String::new(),
            ..Default::default()
        }],
        total: 1,
    };
    let (mut app, _commands) = app_with(vec![read], &dir, true);
    app.read_markers = true;
    select(&mut app, 0);
    let shown = screen(&mut app, 100, 30);
    let row = shown
        .lines()
        .find(|line| line.contains("Guten Morgen"))
        .expect("the message's row");
    assert!(row.contains(" translate "), "{shown}");
    // The marker is still at the end of the row, after the button.
    let after = row.split(" translate ").nth(1).unwrap_or_default();
    assert!(after.contains('✓'), "{shown}");
}
