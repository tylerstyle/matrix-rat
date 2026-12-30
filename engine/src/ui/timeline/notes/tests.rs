use super::*;
use crate::model::{ItemRef, Room, RoomKind};
use crate::ui::timeline::lay::build_rows;

fn message(id: &str, body: &str) -> Message {
    Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "alice".to_owned(),
        time: "10:00".to_owned(),
        day: "Today".to_owned(),
        body: body.to_owned(),
        ..Message::default()
    }
}

fn texts(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| {
            row.line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect()
}

#[test]
fn a_note_is_rows_under_its_message_wrapped_and_labelled() {
    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
    let images = crate::images::ImageStore::new(crate::images::Graphics::halfblocks());
    let mut room = Room::new("!r", "room", RoomKind::Room);
    room.messages = vec![message("a", "Guten Morgen"), message("b", "second")];
    let mut notes = Notes::default();
    let all = |_: &Message, _: NoteKind, _: &Note| true;
    let plain = build_rows(&room, 30, &theme, None, &images);
    // Without notes nothing changes.
    assert_eq!(
        texts(&add(plain.clone(), &room, &notes, &all, 30, &theme)),
        texts(&plain)
    );

    notes.set(
        "$a",
        NoteKind::Translation,
        NoteState::Done("Good morning to all of you over there".into()),
    );
    notes.set("$a", NoteKind::Transcript, NoteState::Running);
    notes.set("$b", NoteKind::Translation, NoteState::Failed("no".into()));
    notes.set(
        "$elsewhere",
        NoteKind::Translation,
        NoteState::Done("x".into()),
    );
    let rows = add(plain.clone(), &room, &notes, &all, 30, &theme);
    let shown = texts(&rows);
    let at = shown.iter().position(|row| row.contains("Guten")).unwrap();
    assert_eq!(
        shown[at + 1..at + 5],
        [
            "  ┊ transcribing…",
            "  ┊ translation: Good morning",
            "  ┊ to all of you over there",
            // The next message of the run, with its dot after the notes.
            "· second",
        ]
    );
    assert_eq!(shown.last().unwrap(), "  ┊ translation: no");
    // Every row fits, belongs to its message and selects it.
    for row in &rows {
        assert!(row.line.width() <= 30);
    }
    assert_eq!(rows[at + 2].msg, Some(0));
    assert_eq!(rows[at + 2].source, 0);
    assert_eq!(rows.last().unwrap().source, 1);

    // Hidden: no rows; shown again: the same rows.
    notes.toggle_hidden("$a", NoteKind::Translation);
    notes.remove("$a", NoteKind::Transcript);
    let hidden = texts(&add(plain.clone(), &room, &notes, &all, 30, &theme));
    assert!(!hidden.iter().any(|row| row.contains("Good morning")));
    notes.toggle_hidden("$a", NoteKind::Translation);
    let again = texts(&add(plain.clone(), &room, &notes, &all, 30, &theme));
    assert!(again.iter().any(|row| row.contains("Good morning")));

    // A very narrow pane still gets rows that fit.
    for max in 1..12 {
        for row in add(
            build_rows(&room, max, &theme, None, &images),
            &room,
            &notes,
            &all,
            max,
            &theme,
        ) {
            assert!(row.line.width() <= max.max(INDENT.len() + width(BAR) + 1));
        }
    }
}

#[test]
fn a_note_that_is_not_of_its_message_any_more_is_not_drawn() {
    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
    let images = crate::images::ImageStore::new(crate::images::Graphics::halfblocks());
    let mut room = Room::new("!r", "room", RoomKind::Room);
    room.messages = vec![message("a", "Guten Morgen"), message("b", "second")];
    let mut notes = Notes::default();
    notes.set("$a", NoteKind::Translation, NoteState::Done("first".into()));
    notes.set("$b", NoteKind::Translation, NoteState::Done("other".into()));
    let plain = build_rows(&room, 30, &theme, None, &images);
    let only_b = |message: &Message, _: NoteKind, _: &Note| message.id == "b";
    let shown = texts(&add(plain, &room, &notes, &only_b, 30, &theme)).join("\n");
    assert!(
        !shown.contains("first") && shown.contains("other"),
        "{shown}"
    );
}

fn button(kind: NoteKind, label: &'static str) -> NoteButton {
    NoteButton { kind, label }
}

#[test]
fn buttons_go_to_the_free_end_of_a_row_or_nowhere() {
    let hear = button(NoteKind::Transcript, "transcribe");
    let read = button(NoteKind::Translation, "translate");
    let one = Buttons {
        fixed: vec![hear],
        lit: Vec::new(),
    };
    // " transcribe " is twelve columns, and two are kept free before it.
    assert_eq!(
        place(&one, 20, 40),
        Some(vec![(28, " transcribe ".to_owned(), NoteKind::Transcript)])
    );
    assert_eq!(place(&one, 26, 40).unwrap()[0].0, 28);
    assert_eq!(place(&one, 27, 40), None);
    assert_eq!(place(&Buttons::default(), 0, 40), None);

    // The one that only shows on a lit message goes to the left: the other stays
    // where it was, to the column.
    let two = Buttons {
        fixed: vec![hear],
        lit: vec![read],
    };
    assert_eq!(
        place(&two, 5, 40).unwrap(),
        [
            (16, " translate ".to_owned(), NoteKind::Translation),
            (28, " transcribe ".to_owned(), NoteKind::Transcript),
        ]
    );
    // No room for both: the fixed one alone, still in its place, on the same row.
    assert_eq!(place(&two, 14, 40).map(|placed| placed.len()), Some(2));
    assert_eq!(place(&two, 15, 40), place(&one, 15, 40));
    assert_eq!(place(&two, 27, 40), None);
    // Alone, the lit one takes the right end.
    let lit = Buttons {
        fixed: Vec::new(),
        lit: vec![read],
    };
    assert_eq!(
        place(&lit, 5, 40),
        Some(vec![(29, " translate ".to_owned(), NoteKind::Translation)])
    );
    assert_eq!(place(&lit, 28, 40), None);
}

#[test]
fn the_free_part_of_a_row_ends_before_its_read_marker() {
    // No marker: all of the row after its text, blanks in it or not.
    let mut row = Row::plain(
        Line::from(vec![
            Span::raw("  "),
            Span::raw("hello"),
            Span::raw(" "),
            Span::raw("(edited)"),
        ]),
        Some(0),
    );
    assert_eq!(free_part(&row, 40), (16, 40));
    // Text, blanks, marker: the buttons end two columns before the marker.
    row.free = Free::Before { text: 16, at: 37 };
    assert_eq!(free_part(&row, 40), (16, 35));
    // The row that names the sender has no room for them.
    row.free = Free::Nowhere;
    let (taken, end) = free_part(&row, 40);
    assert_eq!(place(&lit_one(), taken, end), None);
}

fn lit_one() -> Buttons {
    Buttons {
        fixed: Vec::new(),
        lit: vec![button(NoteKind::Translation, "translate")],
    }
}
