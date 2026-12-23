//! ratatui's crossterm backend, with one thing put right: what is written beside an
//! emoji that ends in U+FE0F.
//!
//! ratatui's diff sends the second column of such an emoji too when it held other text
//! before (some terminals leave that text there). `CrosstermBackend` (0.1.2) writes that
//! cell without moving the cursor, because it takes the cursor to be one column on; it is
//! two columns on, so the cell, and all that follows it in the row, lands one column too
//! far right: after a chat switch "🧛‍♂️💋🦄" lost its 💋, whose half the 🦄 was written over
//! (ratatui issue #2651).
//!
//! ratatui's own fix (PR #2721, in no release yet) moves the cursor back to that column
//! first. That is not enough here: a terminal that keeps an emoji as one glyph of two
//! columns (Ghostty, kitty) removes the whole emoji when one of its columns is written to.
//! So the blank goes first here and the emoji over it, which leaves the emoji on every
//! terminal and nothing beside it. This stays needed when that fix is released.

use std::io::{self, Write};
use std::iter::Fuse;

use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::{Cell, CellWidth};
use ratatui::layout::{Position, Size};

/// The backend of the app's terminal: see the module's text.
pub struct TermBackend<W: Write>(CrosstermBackend<W>);

impl<W: Write> TermBackend<W> {
    pub fn new(out: W) -> Self {
        Self(CrosstermBackend::new(out))
    }
}

/// What is written between frames (titles, pictures) goes to the same place.
impl<W: Write> Write for TermBackend<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Write::flush(&mut self.0)
    }
}

impl<W: Write> Backend for TermBackend<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut cells = EmojiLast::new(content);
        loop {
            self.0.draw(&mut cells)?;
            if !cells.next_run() {
                return Ok(());
            }
        }
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.0.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.0.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.0.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.0.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.0.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.0.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.0.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.0.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.0.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.0)
    }
}

type Update<'a> = (u16, u16, &'a Cell);

/// The cells of a frame, each emoji with U+FE0F after the blanks of its own further
/// columns. Something visible that stands in one of them (a popup's edge over the emoji's
/// second half) is written after it, as it is meant to cover it, in a run of its own: the
/// inner backend begins each run by moving the cursor.
///
/// A blank is always taken for the emoji's own, whatever its colours: they do not tell.
/// `Paragraph` leaves an emoji's second cell as the area was, so with a background of its
/// own the emoji's blank looks just like a blank laid over it, and an emoji lost is worse
/// than half of one beside a surface without an edge. What the app lays over text has a
/// border.
struct EmojiLast<'a, I: Iterator<Item = Update<'a>>> {
    cells: Fuse<I>,
    /// An emoji whose further columns may still come.
    held: Option<Update<'a>>,
    /// The cell that was looked at to see that they do not.
    ahead: Option<Update<'a>>,
    /// The run ends here; [`Self::next_run`] begins the next one.
    cut: bool,
}

impl<'a, I: Iterator<Item = Update<'a>>> EmojiLast<'a, I> {
    fn new(cells: I) -> Self {
        Self {
            cells: cells.fuse(),
            held: None,
            ahead: None,
            cut: false,
        }
    }

    /// Whether there is another run to draw.
    fn next_run(&mut self) -> bool {
        std::mem::take(&mut self.cut)
    }
}

impl<'a, I: Iterator<Item = Update<'a>>> Iterator for EmojiLast<'a, I> {
    type Item = Update<'a>;

    fn next(&mut self) -> Option<Update<'a>> {
        if self.cut {
            return None;
        }
        loop {
            let update = self.ahead.take().or_else(|| self.cells.next());
            let Some(emoji) = self.held else {
                let update = update?;
                if !is_wide_vs16(update.2) {
                    return Some(update);
                }
                self.held = Some(update);
                continue;
            };
            match update {
                Some(update) if is_under(emoji, update) => {
                    if update.2.symbol() == " " {
                        return Some(update);
                    }
                    self.cut = true;
                    self.ahead = Some(update);
                }
                other => self.ahead = other,
            }
            return self.held.take();
        }
    }
}

/// An emoji of two columns with U+FE0F: the only symbol whose further columns ratatui's
/// diff sends as well. (Not the cells of a kitty picture, which are wide too.)
fn is_wide_vs16(cell: &Cell) -> bool {
    let symbol = cell.symbol();
    symbol.len() > '\u{FE0F}'.len_utf8() && symbol.contains('\u{FE0F}') && cell.cell_width() > 1
}

/// Whether `other` stands in one of the further columns of `emoji`.
fn is_under(emoji: Update<'_>, other: Update<'_>) -> bool {
    let (x, y, cell) = emoji;
    other.1 == y && other.0 > x && other.0 - x < cell.cell_width()
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::{Buffer, CellWidth};
    use ratatui::layout::Rect;
    use ratatui::style::Style;
    use unicode_segmentation::UnicodeSegmentation;

    use super::*;

    /// Man vampire (joined, ends in U+FE0F), kiss mark, unicorn: the message of the report.
    const REPORTED: &str = "🧛\u{200D}♂\u{FE0F}💋🦄";

    /// A terminal that keeps a wide symbol as one glyph, as Ghostty and kitty do: what
    /// writes to one of its columns removes all of it.
    struct Glyphs {
        width: usize,
        rows: Vec<Vec<Column>>,
        at: (usize, usize),
    }

    #[derive(Clone, PartialEq)]
    enum Column {
        Symbol(String),
        /// The second column of the symbol to the left.
        Tail,
    }

    impl Glyphs {
        fn new(width: u16, height: u16) -> Self {
            let blank = Column::Symbol(" ".to_owned());
            Self {
                width: width.into(),
                rows: vec![vec![blank; width.into()]; height.into()],
                at: (0, 0),
            }
        }

        fn erase(&mut self, x: usize, y: usize) {
            let blank = Column::Symbol(" ".to_owned());
            let row = &mut self.rows[y];
            if row[x] == Column::Tail {
                row[x - 1] = blank.clone();
            }
            if row.get(x + 1) == Some(&Column::Tail) {
                row[x + 1] = blank.clone();
            }
            row[x] = blank;
        }

        fn print(&mut self, text: &str) {
            for symbol in text.graphemes(true) {
                let (x, y) = self.at;
                let wide = symbol.cell_width() > 1;
                assert!(
                    x + usize::from(wide) < self.width,
                    "{symbol:?} is written past the end of row {y}"
                );
                self.erase(x, y);
                if wide {
                    self.erase(x + 1, y);
                    self.rows[y][x + 1] = Column::Tail;
                }
                self.rows[y][x] = Column::Symbol(symbol.to_owned());
                self.at.0 += if wide { 2 } else { 1 };
            }
        }

        /// Takes what the backend wrote: text, cursor moves, and colours (left out).
        fn take(&mut self, bytes: &[u8]) {
            let mut rest = std::str::from_utf8(bytes).unwrap();
            while let Some(escape) = rest.find('\x1b') {
                self.print(&rest[..escape]);
                let sequence = rest[escape..].strip_prefix("\x1b[").unwrap();
                let end = sequence.find(|c: char| c.is_ascii_alphabetic()).unwrap();
                match &sequence[end..=end] {
                    "H" => {
                        let (row, column) = sequence[..end].split_once(';').unwrap();
                        self.at = (
                            column.parse::<usize>().unwrap() - 1,
                            row.parse::<usize>().unwrap() - 1,
                        );
                    }
                    "m" => {}
                    other => panic!("unexpected sequence {other}"),
                }
                rest = &sequence[end + 1..];
            }
            self.print(rest);
        }

        fn shown(&self) -> Vec<String> {
            let row = |row: &Vec<Column>| {
                row.iter()
                    .filter_map(|column| match column {
                        Column::Symbol(symbol) => Some(symbol.as_str()),
                        Column::Tail => None,
                    })
                    .collect::<String>()
            };
            self.rows.iter().map(row).collect()
        }
    }

    fn frame(rows: &[&str], width: u16) -> Buffer {
        let mut buffer = Buffer::empty(Rect::new(0, 0, width, rows.len() as u16));
        for (y, row) in rows.iter().enumerate() {
            buffer.set_string(0, y as u16, row, Style::new());
        }
        buffer
    }

    /// The screen after `frames`, each drawn over the one before it.
    fn screen(frames: &[Buffer]) -> Vec<String> {
        let area = frames[0].area;
        let mut terminal = Glyphs::new(area.width, area.height);
        let mut before = Buffer::empty(area);
        for next in frames {
            let mut bytes = Vec::new();
            TermBackend::new(&mut bytes)
                .draw(before.diff(next).into_iter())
                .unwrap();
            terminal.take(&bytes);
            before = next.clone();
        }
        terminal.shown()
    }

    #[test]
    fn an_emoji_message_is_whole_after_another_rooms_text_stood_there() {
        let old = frame(&["the other room's text", "and more of it here"], 24);
        let new = frame(&[&format!("{REPORTED} and words"), "next"], 24);
        assert_eq!(
            screen(&[old, new]),
            [pad(&format!("{REPORTED} and words"), 24), pad("next", 24)]
        );
    }

    /// Whatever stood on the screen before, a frame looks as it does on an empty one.
    #[test]
    fn what_a_row_held_before_leaves_nothing_behind() {
        let rows = [
            "",
            "plain words in a row",
            "the end is wide 💋💋💋",
            REPORTED,
            "🧛\u{200D}♂\u{FE0F}🧛\u{200D}♂\u{FE0F}❤\u{FE0F}❤\u{FE0F}",
            "a❤\u{FE0F}b❤\u{FE0F}c 💋 d",
            "❤\u{FE0F}",
            "💋❤\u{FE0F}💋",
        ];
        for old in rows {
            for new in rows {
                let (old, new) = (frame(&[old, old], 24), frame(&[new, "x"], 24));
                assert_eq!(screen(&[old, new.clone()]), screen(&[new]));
            }
        }
    }

    #[test]
    fn a_popups_edge_over_an_emojis_second_half_is_drawn_in_its_place() {
        let old = frame(&["some other words here"], 24);
        let mut new = frame(&["ab❤\u{FE0F}cd"], 24);
        new[(3, 0)].set_symbol("│");
        // The emoji's first half is gone with the second, as the terminal does it.
        assert_eq!(screen(&[old, new]), [pad("ab │cd", 24)]);
    }

    /// `Paragraph` leaves the second cell of a highlighted emoji in the area's colours:
    /// that blank is the emoji's own all the same.
    #[test]
    fn a_highlighted_emoji_in_a_coloured_paragraph_is_whole() {
        use ratatui::style::{Color, Stylize};
        use ratatui::text::{Line, Span};
        use ratatui::widgets::{Paragraph, Widget};

        let old = frame(&["some other words here"], 24);
        let mut new = Buffer::empty(old.area);
        let line = Line::from(vec![
            Span::raw("ab"),
            Span::raw("❤\u{FE0F}").bg(Color::Red),
            Span::raw("cd"),
        ]);
        Paragraph::new(line)
            .bg(Color::Blue)
            .render(new.area, &mut new);
        assert_eq!((new[(2, 0)].bg, new[(3, 0)].bg), (Color::Red, Color::Blue));
        assert_eq!(screen(&[old, new]), [pad("ab❤\u{FE0F}cd", 24)]);
    }

    #[test]
    fn cells_that_need_no_care_are_written_as_the_inner_backend_writes_them() {
        let old = frame(&["the old text of the row"], 24);
        for row in ["the new text", "wide 💋🦄 ones", ""] {
            let new = frame(&[row], 24);
            let (mut ours, mut inner) = (Vec::new(), Vec::new());
            TermBackend::new(&mut ours)
                .draw(old.diff(&new).into_iter())
                .unwrap();
            CrosstermBackend::new(&mut inner)
                .draw(old.diff(&new).into_iter())
                .unwrap();
            assert_eq!(ours, inner);
        }
    }

    /// `row` and blanks up to `width` columns.
    fn pad(row: &str, width: usize) -> String {
        let row = row.trim_end();
        let columns: usize = row
            .graphemes(true)
            .map(|g| usize::from(g.cell_width()))
            .sum();
        format!("{row}{}", " ".repeat(width - columns))
    }
}
