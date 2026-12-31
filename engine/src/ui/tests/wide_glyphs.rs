//! Characters that take two columns, or that are counted as fewer than they take: what is written
//! after them does not cover them, and a window's border stays whole beside them.

use super::*;

/// The sidebar drew a room's row with ratatui's `Line`, which counts "لا" as one
/// column though it takes two cells: the call mark after the name began early and
/// covered the end of the name (found in review).
#[test]
fn a_mark_after_an_arabic_room_name_in_the_sidebar_leaves_the_name_whole() {
    let mut app = App::demo();
    let open = app.open_index().expect("a room is open");
    app.rooms[open].name = "لا لا".into();
    app.rooms[open].call_participants = 1;
    let (width, height) = (120, 30);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
    let buffer = terminal.backend().buffer();
    let rows: Vec<String> = (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect();
    assert!(
        rows.iter().any(|row| row.contains("لا لا ● call")),
        "{rows:#?}"
    );
}

/// Each span starts where the one before it ended on the screen, also after "لا",
/// which ratatui's `Line` counts as one column; the line's style is under all of the
/// row, and a centred line is centred by the columns it takes.
#[test]
fn a_line_is_drawn_span_after_span_by_the_cells_they_take() {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Style};
    use ratatui::text::{Line, Span};
    let cells = |buffer: &Buffer| -> Vec<String> {
        buffer
            .content()
            .iter()
            .map(|cell| cell.symbol().to_owned())
            .collect()
    };
    let area = Rect::new(0, 0, 6, 1);
    let line = Line::from(vec![Span::raw("لا"), Span::raw("x")]).style(Style::new().bg(Color::Red));
    let mut buffer = Buffer::empty(area);
    super::draw_line(&mut buffer, area, &line);
    assert_eq!(cells(&buffer), ["ل", "ا", "x", " ", " ", " "]);
    assert!(buffer.content().iter().all(|cell| cell.bg == Color::Red));
    let mut buffer = Buffer::empty(area);
    super::draw_line(&mut buffer, area, &line.clone().centered());
    assert_eq!(cells(&buffer), [" ", "ل", "ا", "x", " ", " "]);
    // Cut where the buffer ends; an area outside it draws nothing.
    let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
    super::draw_line(&mut buffer, Rect::new(0, 0, 9, 3), &line);
    assert_eq!(cells(&buffer), ["ل", "ا"]);
    super::draw_line(&mut buffer, Rect::new(5, 5, 9, 3), &line);
    assert_eq!(cells(&buffer), ["ل", "ا"]);
}

#[test]
fn popup_left_border_clears_wide_glyph_under_edge() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::text::Line;

    let mut app = App::demo();
    let backend = TestBackend::new(40, 10);
    let mut terminal = Terminal::new(backend).unwrap();
    let rect = Rect::new(10, 2, 24, 6);
    terminal
        .draw(|frame| {
            let area = frame.area();
            // Place a 2-column wide glyph at x=9 (straddling columns 9 and 10, right
            // underneath the popup's left border at rect.x = 10).
            frame.render_widget(Line::from("👍"), Rect::new(9, 4, 2, 1));
            let _ = super::modal::popup(frame, &mut app, area, rect, "Test", "Esc close");
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    assert_eq!(
        buf[(9, 4)].symbol(),
        " ",
        "wide glyph left of popup border must be blanked"
    );
    assert_eq!(
        buf[(10, 4)].symbol(),
        "│",
        "popup left border must remain intact"
    );
}

/// Help, the find bar and the completion list draw their own borders over the chat.
#[test]
fn help_find_and_completion_keep_their_left_border_beside_a_wide_glyph() {
    use super::hit::HitId;
    use crate::model::Message;

    let (width, height) = (120, 30);
    let drawn = |app: &mut App| {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| super::draw(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    };
    type Overlay = (&'static str, fn(&mut App));
    let overlays: [Overlay; 3] = [
        ("help", |app| app.perform(Action::ToggleHelp)),
        ("the find bar", |app| app.perform(Action::Search)),
        ("the completion list", |app| {
            for letter in "some words and :smi".chars() {
                app.on_event(key(KeyCode::Char(letter)));
            }
        }),
    ];
    let mut wrong = Vec::new();
    for (name, open) in overlays {
        let mut beside = 0;
        // The glyphs of the chat begin on every second column: these, or the others.
        for before in ["", "x"] {
            let mut app = App::demo();
            app.sidebar.hidden = true;
            let room = app.active;
            app.rooms[room].messages = (0..40)
                .map(|index| Message {
                    id: format!("m{index}"),
                    sender: "bob".into(),
                    time: "12:00".into(),
                    day: "Today".into(),
                    body: format!("{before}{}", "漢".repeat(50)),
                    ..Message::default()
                })
                .collect();
            let chat = drawn(&mut app);
            open(&mut app);
            let buffer = drawn(&mut app);
            let rect = app
                .hits
                .last_rect_of(HitId::Overlay)
                .unwrap_or_else(|| panic!("{name} is not open"));
            for y in rect.y..rect.bottom() {
                if crate::text::width(chat[(rect.x - 1, y)].symbol()) < 2 {
                    continue;
                }
                beside += 1;
                let (left, border) = (&buffer[(rect.x - 1, y)], &buffer[(rect.x, y)]);
                if left.symbol() != " " || !["╭", "│", "╰"].contains(&border.symbol()) {
                    wrong.push(format!(
                        "{name}, row {y}: {:?}, then {:?}",
                        left.symbol(),
                        border.symbol()
                    ));
                }
            }
        }
        assert!(beside > 0, "no wide glyph stood beside {name}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
