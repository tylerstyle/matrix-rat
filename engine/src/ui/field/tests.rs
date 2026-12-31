use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::{Position, Rect};

use super::{Field, form_field};
use crate::lineedit::LineEdit;
use crate::theme::Theme;
use crate::ui::hit::{HitId, HitMap, InputTarget};

const TARGET: InputTarget = InputTarget::Keyword;

/// How a field looks on a row of this many columns, its clicks, and where the cursor is.
fn drawn(
    columns: u16,
    typed: &str,
    field: impl for<'a> Fn(Field<'a>) -> Field<'a>,
) -> (String, Vec<(Rect, HitId)>, Option<Position>) {
    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
    let (mut hits, mut typed) = (HitMap::default(), LineEdit::from(typed));
    let mut terminal = Terminal::new(TestBackend::new(30, 1)).unwrap();
    terminal
        .draw(|frame| {
            let field = field(Field::new("Drink", &mut typed, TARGET));
            form_field(frame, &mut hits, &theme, Rect::new(0, 0, columns, 1), field);
        })
        .unwrap();
    let backend = terminal.backend();
    let row = (0..30)
        .map(|x| backend.buffer()[(x, 0)].symbol())
        .collect::<String>();
    let cursor = backend.cursor_visible().then(|| backend.cursor_position());
    (row.trim_end().to_owned(), hits.entries().to_vec(), cursor)
}

fn label(columns: u16) -> (Rect, HitId) {
    (Rect::new(0, 0, columns, 1), HitId::InputLabel(TARGET))
}

fn value(columns: u16) -> (Rect, HitId) {
    (Rect::new(13, 0, columns, 1), HitId::Input(TARGET))
}

#[test]
fn a_field_takes_clicks_on_its_label_and_its_text_and_has_the_cursor() {
    let (row, hits, cursor) = drawn(24, "tea", |field| field.focused(true));
    assert_eq!(row, "Drink        tea_______");
    assert_eq!(hits, [label(24), value(11)]);
    assert_eq!(cursor, Some(Position::new(16, 0)));
    let (_, hits, cursor) = drawn(24, "tea", |field| field);
    assert_eq!(hits, [label(24), value(11)]);
    assert_eq!(cursor, None);
}

#[test]
fn a_masked_field_shows_no_letter_of_what_is_typed() {
    let (row, ..) = drawn(24, "tea", |field| field.masked(true).focused(true));
    assert_eq!(row, "Drink        •••_______");
}

#[test]
fn a_field_that_waits_takes_no_click_and_has_no_cursor() {
    let (row, hits, cursor) = drawn(24, "tea", |field| field.focused(true).waiting(true));
    assert_eq!(row, "Drink        tea_______");
    assert_eq!((hits.len(), cursor), (0, None));
}

#[test]
fn a_field_for_a_file_of_the_browser_is_clicked_as_a_whole() {
    let (_, hits, cursor) = drawn(24, "tea", |field| field.focused(true).picker(true));
    assert_eq!(hits, [(Rect::new(0, 0, 24, 1), HitId::Input(TARGET))]);
    assert_eq!(cursor, None);
}

#[test]
fn a_mark_stands_before_what_is_typed_and_is_no_part_of_it() {
    let (row, hits, cursor) = drawn(24, "tea", |field| field.mark("#").focused(true));
    assert_eq!(row, "Drink        #tea______");
    assert_eq!(cursor, Some(Position::new(17, 0)));
    let text = (Rect::new(14, 0, 10, 1), HitId::Input(TARGET));
    assert_eq!(hits, [label(24), text]);
}

#[test]
fn the_hint_of_an_empty_field_goes_when_it_has_the_focus() {
    let hint =
        |typed, focused| drawn(24, typed, move |field| field.hint("(any)").focused(focused)).0;
    assert_eq!(hint("", false), "Drink        (any)_____");
    assert_eq!(hint("", true), "Drink        __________");
    assert_eq!(hint("tea", false), "Drink        tea_______");
    let (row, ..) = drawn(20, "", |field| field.hint("whatever you like"));
    assert_eq!(row, "Drink        whate…");
}

#[test]
fn a_field_with_no_room_but_for_its_label_has_the_cursor_at_its_end() {
    let (row, hits, cursor) = drawn(9, "tea", |field| field.focused(true));
    assert_eq!(row, "Drink");
    assert_eq!(hits, [label(9)]);
    assert_eq!(cursor, Some(Position::new(8, 0)));
}
