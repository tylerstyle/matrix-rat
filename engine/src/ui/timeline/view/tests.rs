use ratatui::layout::Rect;
use ratatui::text::Line;

use super::InView;
use crate::app::TimelineState;
use crate::model::Message;
use crate::ui::timeline::row::{ImageRow, Row};

/// Rows of messages: `(1, None)` is a row of text of the second one, `(1, Some(2))` the third row that
/// its picture takes.
fn rows(of: &[(usize, Option<u16>)]) -> Vec<Row> {
    of.iter()
        .map(|(message, picture)| Row {
            image: picture.map(|row| ImageRow {
                row,
                cols: 9,
                rows: 3,
            }),
            ..Row::plain(Line::default(), Some(*message))
        })
        .collect()
}

/// The pictures in view: whose, from which of its rows on, and where.
fn pictures(rows: &[Row], area: Rect, top: usize) -> Vec<(usize, u16, Rect)> {
    InView::new(rows, area, top)
        .painted(|row| row.image)
        .map(|(slot, message, rect)| (message, slot.row, rect))
        .collect()
}

#[test]
fn a_short_conversation_sits_at_the_bottom_of_the_view() {
    let rows = rows(&[(0, None), (1, None), (1, None)]);
    let lines = |height, top| {
        let seen = InView::new(&rows, Rect::new(4, 10, 30, height), top);
        let of = |(rect, row): (Rect, &Row)| (rect.y, row.source);
        seen.rows().map(of).collect::<Vec<_>>()
    };
    assert_eq!(lines(5, 0), [(12, 0), (13, 1), (14, 1)]);
    assert_eq!(lines(3, 0), [(10, 0), (11, 1), (12, 1)]);
    assert_eq!(lines(2, 1), [(10, 1), (11, 1)]);
    let seen = InView::new(&rows, Rect::new(4, 10, 30, 1), 1);
    assert_eq!(seen.messages(), Some(1..=1));
    assert_eq!(
        InView::new(&[], Rect::new(4, 10, 30, 5), 0).messages(),
        None
    );
}

#[test]
fn a_picture_is_painted_once_over_those_of_its_rows_that_are_in_view() {
    let (picture, text) = (Some, None);
    let of = [
        (0, picture(0)),
        (0, picture(1)),
        (0, picture(2)),
        (1, picture(0)),
        (1, picture(1)),
        (1, picture(2)),
        (1, text),
        (2, text),
        (3, picture(0)),
        (3, picture(1)),
        (3, picture(2)),
    ];
    let rows = rows(&of);
    let at = |y, height| Rect::new(3, y, 28, height);
    // Two pictures without a row between them are two.
    let all = Rect::new(1, 0, 30, 11);
    let every = [(0, 0, at(0, 3)), (1, 0, at(3, 3)), (3, 0, at(8, 3))];
    assert_eq!(pictures(&rows, all, 0), every);
    // Cut off at the top of the view and at its bottom.
    let some = [(0, 2, at(5, 1)), (1, 0, at(6, 3)), (3, 0, at(11, 1))];
    assert_eq!(pictures(&rows, Rect::new(1, 5, 30, 7), 2), some);
    // The view is lower than the picture.
    assert_eq!(
        pictures(&rows, Rect::new(1, 5, 30, 1), 4),
        [(1, 1, at(5, 1))]
    );
    // Too narrow for anything beside the indent.
    let narrow = pictures(&rows, Rect::new(1, 0, 1, 11), 0);
    assert!(narrow.iter().all(|(.., rect)| rect.width == 0));
}

#[test]
fn a_page_around_the_view_is_near() {
    let rows = rows(&[(0, None); 20]);
    let near = |height, top| {
        let seen = InView::new(&rows, Rect::new(0, 0, 9, height), top);
        let first = seen.near().as_ptr_range().start;
        let before = rows.iter().take_while(|row| !std::ptr::eq(*row, first));
        (before.count(), seen.near().len())
    };
    assert_eq!(near(4, 8), (4, 12));
    assert_eq!(near(4, 1), (0, 9));
    assert_eq!(near(4, 16), (12, 8));
    assert_eq!(near(30, 0), (0, 20));
}

#[test]
fn only_a_view_that_does_not_follow_the_newest_message_remembers_where_it_is() {
    let rows = rows(&[(0, None), (1, None), (2, None)]);
    let messages: Vec<Message> = ["a", "b", "c"]
        .iter()
        .map(|id| Message {
            id: (*id).to_owned(),
            ..Message::default()
        })
        .collect();
    let remembers = |top, scroll, detached| {
        let view = TimelineState {
            scroll,
            detached,
            ..TimelineState::default()
        };
        let seen = InView::new(&rows, Rect::new(0, 0, 9, 2), top);
        seen.anchor(&view, &messages).is_some()
    };
    assert!(!remembers(1, 0, false));
    assert!(remembers(0, 1, false));
    assert!(remembers(1, 0, true));
}
