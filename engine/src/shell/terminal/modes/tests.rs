use crossterm::Command;
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use ratatui::widgets::Paragraph;

use super::{EnableMouseButtons, KITTY_DELETE_ALL, POP_TITLE, PUSH_TITLE, restore_modes_to};

/// A terminal that cannot say where its cursor is, as while the event stream's reader
/// thread waits: asking returns an error instead of the two-second wait.
struct NoCursorAnswer(TestBackend);

impl Backend for NoCursorAnswer {
    type Error = std::io::Error;

    fn draw<'a, I>(&mut self, content: I) -> std::io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.0.draw(content).map_err(|never| match never {})
    }
    fn hide_cursor(&mut self) -> std::io::Result<()> {
        self.0.hide_cursor().map_err(|never| match never {})
    }
    fn show_cursor(&mut self) -> std::io::Result<()> {
        self.0.show_cursor().map_err(|never| match never {})
    }
    fn get_cursor_position(&mut self) -> std::io::Result<Position> {
        Err(std::io::Error::other("not read within a normal duration"))
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> std::io::Result<()> {
        self.0
            .set_cursor_position(position)
            .map_err(|never| match never {})
    }
    fn clear(&mut self) -> std::io::Result<()> {
        self.0.clear().map_err(|never| match never {})
    }
    fn clear_region(&mut self, clear_type: ClearType) -> std::io::Result<()> {
        self.0
            .clear_region(clear_type)
            .map_err(|never| match never {})
    }
    fn size(&self) -> std::io::Result<Size> {
        self.0.size().map_err(|never| match never {})
    }
    fn window_size(&mut self) -> std::io::Result<WindowSize> {
        self.0.window_size().map_err(|never| match never {})
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush().map_err(|never| match never {})
    }
}

fn screen(terminal: &Terminal<NoCursorAnswer>) -> String {
    let buffer = terminal.backend().0.buffer();
    buffer.content().iter().map(Cell::symbol).collect()
}

#[test]
fn clearing_asks_the_terminal_nothing_and_the_next_draw_writes_every_cell() {
    let mut terminal = Terminal::new(NoCursorAnswer(TestBackend::new(12, 2))).unwrap();
    let draw = |terminal: &mut Terminal<NoCursorAnswer>| {
        terminal
            .draw(|frame| frame.render_widget(Paragraph::new("hello"), frame.area()))
            .unwrap();
    };
    draw(&mut terminal);
    assert!(screen(&terminal).starts_with("hello"));
    // ratatui's own clear would fail here: it asks where the cursor is first.
    crate::shell::terminal::clear(&mut terminal).expect("clearing must not ask for the cursor");
    assert_eq!(screen(&terminal).trim(), "", "the screen is cleared");
    // The same frame again: written in full, not left out as unchanged.
    draw(&mut terminal);
    assert!(screen(&terminal).starts_with("hello"));
}

#[test]
fn mouse_capture_enables_buttons_and_drag_without_any_motion() {
    let mut ansi = String::new();
    EnableMouseButtons.write_ansi(&mut ansi).unwrap();
    assert!(ansi.contains("\x1b[?1000h"));
    assert!(ansi.contains("\x1b[?1002h"));
    assert!(ansi.contains("\x1b[?1015h"));
    assert!(ansi.contains("\x1b[?1006h"));
    assert!(!ansi.contains("1003"));
}

#[test]
fn the_title_is_saved_and_put_back_on_the_terminals_title_stack() {
    // xterm's window manipulation: 22 saves, 23 restores; 0 is both the window
    // and the icon title, which the title we set (OSC 0) changes together.
    assert_eq!(PUSH_TITLE, "\x1b[22;0t");
    assert_eq!(POP_TITLE, "\x1b[23;0t");
}

/// A7-5: `restore()` clears Kitty graphics right before `LeaveAlternateScreen` iff
/// `KITTY_GRAPHICS` is active.
#[test]
fn restore_emits_kitty_delete_all_before_leave_alt_screen_only_when_active() {
    let mut with_kitty = Vec::new();
    let playing = "\x1b_Ga=d,d=I,q=2,i=7\x1b\\";
    restore_modes_to(&mut with_kitty, true, true, playing);
    let with_kitty = String::from_utf8(with_kitty).unwrap();
    let end_sync = with_kitty
        .find("\x1b[?2026l")
        .expect("EndSynchronizedUpdate");
    let kitty_del = with_kitty
        .find(KITTY_DELETE_ALL)
        .expect("KITTY_DELETE_ALL when kitty graphics active");
    let leave_alt = with_kitty
        .find("\x1b[?1049l")
        .expect("LeaveAlternateScreen");
    assert!(
        end_sync < kitty_del && kitty_del < leave_alt,
        "expected EndSync < KittyDeleteAll < LeaveAlt: {with_kitty:?}"
    );
    // On the screen they are on, too: the main screen has pictures of its own.
    let animation = with_kitty.find(playing).expect("the picture that plays");
    assert!(end_sync < animation && animation < kitty_del);

    let mut without_kitty = Vec::new();
    restore_modes_to(&mut without_kitty, false, false, "");
    let without_kitty = String::from_utf8(without_kitty).unwrap();
    assert!(
        !without_kitty.contains(KITTY_DELETE_ALL),
        "must not emit Kitty graphics delete when inactive: {without_kitty:?}"
    );
    assert!(without_kitty.contains("\x1b[?1049l"));
}
