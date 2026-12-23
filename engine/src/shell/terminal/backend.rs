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
//!
//! It also holds what is left to send of a frame of a picture that plays (see
//! [`super::motion`]), as nothing else about pictures may be written in the middle of one.

use std::io::{self, Write};
use std::iter::Fuse;

use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::{Cell, CellWidth};
use ratatui::layout::{Position, Size};

use super::motion::{FOR_CRASH, ForCrash};

/// The backend of the app's terminal: see the module's text.
pub struct TermBackend<W: Write> {
    inner: CrosstermBackend<W>,
    /// The escape sequences of a picture's frame that were not written yet, from `written`
    /// on. While there are any, the terminal waits for the rest of that frame and takes no
    /// other graphics command (text it does): whatever else is about pictures waits, or has
    /// the frame finished first.
    frame: Vec<u8>,
    written: usize,
    /// The pictures the terminal is told to delete at the end of `frame`, until that is out.
    deletes: Vec<u32>,
    /// What the panic hook knows of all this.
    crash: &'static ForCrash,
}

impl<W: Write> TermBackend<W> {
    pub fn new(out: W) -> Self {
        Self::with_crash_notes(out, &FOR_CRASH)
    }

    /// `crash`: what the panic hook is told, one of its own for a test.
    pub(super) fn with_crash_notes(out: W, crash: &'static ForCrash) -> Self {
        Self {
            inner: CrosstermBackend::new(out),
            frame: Vec::new(),
            written: 0,
            deletes: Vec::new(),
            crash,
        }
    }

    /// Keeps for the panic hook which pictures the terminal has frames of: `ids`, and those
    /// it was told to delete, but only after a frame that is not all out yet.
    pub fn remember(&self, ids: impl IntoIterator<Item = u32>) {
        self.crash.remember(ids, &self.deletes);
    }

    /// All that was written so far has left the app. Not before that is a frame closed, or a
    /// picture deleted: what is still held back is thrown away in a crash.
    fn all_out(&mut self) {
        if !self.frame_open() {
            self.deletes.clear();
            self.crash.frame_open(false);
        }
    }

    /// Whether a picture's frame is under way.
    pub fn frame_open(&self) -> bool {
        self.written < self.frame.len()
    }

    /// Takes the escape sequences of a picture's frame, to go out piece by piece.
    pub fn open_frame(&mut self, sequences: Vec<u8>) {
        self.crash.frame_open(true);
        if self.frame_open() {
            self.frame.extend(sequences);
        } else {
            self.frame = sequences;
            self.written = 0;
        }
    }

    /// Writes the next escape sequence of the frame that is under way. Returns its length.
    pub fn send_piece(&mut self) -> io::Result<usize> {
        let rest = self.frame.get(self.written..).unwrap_or_default();
        let end = rest
            .windows(2)
            .position(|two| two == b"\x1b\\")
            .map_or(rest.len(), |at| at + 2);
        let piece = rest.get(..end).unwrap_or(rest);
        self.inner.write_all(piece)?;
        self.written += end;
        if !self.frame_open() {
            self.frame = Vec::new();
            self.written = 0;
        }
        Write::flush(self)?;
        Ok(end)
    }

    /// Writes all that is left of the frame that is under way.
    pub fn finish_frame(&mut self) -> io::Result<()> {
        let frame = std::mem::take(&mut self.frame);
        let written = std::mem::take(&mut self.written);
        self.inner
            .write_all(frame.get(written..).unwrap_or_default())
    }

    /// Writes commands about pictures: at once, or after the frame that is under way.
    pub fn send_graphics(&mut self, commands: &str) -> io::Result<()> {
        if self.frame_open() {
            self.frame.extend_from_slice(commands.as_bytes());
            self.deletes.extend(deleted_by(commands));
            Ok(())
        } else {
            self.inner.write_all(commands.as_bytes())
        }
    }

    fn draw_cells<'a>(
        &mut self,
        content: impl Iterator<Item = (u16, u16, &'a Cell)>,
    ) -> io::Result<()> {
        let mut cells = EmojiLast::new(content);
        loop {
            self.inner.draw(&mut cells)?;
            if !cells.next_run() {
                return Ok(());
            }
        }
    }
}

/// The pictures that `commands` delete.
fn deleted_by(commands: &str) -> impl Iterator<Item = u32> + '_ {
    commands.split("\x1b_G").filter_map(|command| {
        let keys = command.strip_prefix("a=d,")?.split_once('\x1b')?.0;
        let id = keys.split(',').find_map(|key| key.strip_prefix("i="))?;
        id.parse().ok()
    })
}

/// What is written between frames (titles, pictures) goes to the same place.
impl<W: Write> Write for TermBackend<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Write::flush(&mut self.inner)?;
        self.all_out();
        Ok(())
    }
}

impl<W: Write> Backend for TermBackend<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        if !self.frame_open() {
            return self.draw_cells(content);
        }
        // A new picture travels in a cell.
        let cells: Vec<_> = content.collect();
        if cells
            .iter()
            .any(|(_, _, cell)| cell.symbol().contains("\x1b_G"))
        {
            self.finish_frame()?;
        }
        self.draw_cells(cells.into_iter())
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.inner.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.inner)?;
        self.all_out();
        Ok(())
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

    /// What was written may still be held back, and a crash throws that away.
    #[test]
    fn a_frame_is_over_for_the_panic_hook_when_its_end_has_left_the_app() {
        let known_after = |steps: usize| {
            let crash: &'static ForCrash = Box::leak(Box::new(ForCrash::new()));
            let mut backend = TermBackend::with_crash_notes(Vec::new(), crash);
            backend.remember([4]);
            let frame = b"\x1b_Ga=f,q=2,i=4,m=1;AA\x1b\\\x1b_Ga=f,q=2,m=0;AA\x1b\\";
            backend.open_frame(frame.to_vec());
            if steps > 0 {
                backend.send_piece().unwrap();
            }
            if steps > 1 {
                let delete = "\x1b_Ga=a,q=2,i=4,s=1\x1b\\\x1b_Ga=d,d=I,i=4,q=2\x1b\\";
                backend.send_graphics(delete).unwrap();
                backend.remember([]);
            }
            if steps > 2 {
                backend.finish_frame().unwrap();
                backend.remember([]);
            }
            if steps > 3 {
                Backend::flush(&mut backend).unwrap();
                backend.remember([]);
            }
            crash.take_down()
        };
        let open = "\x1b_Ga=f,q=2,m=0;\x1b\\\x1b_Ga=d,d=I,q=2,i=4\x1b\\";
        for steps in 0..4 {
            assert_eq!(known_after(steps), open, "{steps}");
        }
        assert_eq!(known_after(4), "");
    }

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

    /// Three escape sequences of one frame.
    const FRAME: [&str; 3] = [
        "\x1b_Ga=f,q=2,i=7,z=80,m=1;AAAA\x1b\\",
        "\x1b_Ga=f,q=2,m=1;BBBB\x1b\\",
        "\x1b_Ga=f,q=2,m=0;CCCC\x1b\\",
    ];

    /// What is written by `then` after the first piece of a frame.
    fn in_the_middle_of_a_frame(
        then: impl FnOnce(&mut TermBackend<&mut Vec<u8>>),
    ) -> (String, bool) {
        let mut bytes = Vec::new();
        let mut backend = TermBackend::new(&mut bytes);
        assert!(!backend.frame_open());
        backend.open_frame(FRAME.concat().into_bytes());
        assert_eq!(backend.send_piece().unwrap(), FRAME[0].len());
        assert!(backend.frame_open());
        then(&mut backend);
        let open = backend.frame_open();
        let text = String::from_utf8(bytes).unwrap();
        let after = text.strip_prefix(FRAME[0]).unwrap().to_owned();
        (after, open)
    }

    #[test]
    fn a_pictures_frame_goes_out_one_sequence_at_a_time() {
        let (after, open) = in_the_middle_of_a_frame(|backend| {
            assert_eq!(backend.send_piece().unwrap(), FRAME[1].len());
            assert!(backend.frame_open());
            assert_eq!(backend.send_piece().unwrap(), FRAME[2].len());
        });
        assert_eq!(after, FRAME[1..].concat());
        assert!(!open);
    }

    /// Typing goes on while a frame is sent: only what is about pictures has to wait.
    #[test]
    fn text_is_drawn_in_the_middle_of_a_pictures_frame() {
        let (after, open) = in_the_middle_of_a_frame(|backend| {
            let new = frame(&["typed"], 24);
            let before = Buffer::empty(new.area);
            backend.draw(before.diff(&new).into_iter()).unwrap();
        });
        assert!(after.contains("typed"), "{after:?}");
        assert!(!after.contains("\x1b_G"), "{after:?}");
        assert!(open);
    }

    #[test]
    fn a_new_picture_waits_for_the_end_of_another_ones_frame() {
        let (after, open) = in_the_middle_of_a_frame(|backend| {
            let mut new = frame(&["text"], 24);
            new[(6, 0)].set_symbol("\x1b_Gi=9,a=T;DDDD\x1b\\x");
            let before = Buffer::empty(new.area);
            backend.draw(before.diff(&new).into_iter()).unwrap();
        });
        let rest = after.strip_prefix(&FRAME[1..].concat()).unwrap();
        assert!(rest.contains("text") && rest.contains("i=9"), "{rest:?}");
        assert!(!open);
    }

    #[test]
    fn a_command_about_pictures_waits_for_the_end_of_a_frame() {
        let stop = "\x1b_Ga=a,q=2,i=3,s=1\x1b\\";
        let (after, open) = in_the_middle_of_a_frame(|backend| {
            backend.send_graphics(stop).unwrap();
        });
        assert_eq!(after, "");
        assert!(open);
        let (after, open) = in_the_middle_of_a_frame(|backend| {
            backend.send_graphics(stop).unwrap();
            backend.finish_frame().unwrap();
            // At once, when nothing is under way.
            backend.send_graphics("now").unwrap();
        });
        assert_eq!(after, FRAME[1..].concat() + stop + "now");
        assert!(!open);
    }
}
