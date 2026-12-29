//! Colours that come later: a code block in the open room can be drawn plain at first, because
//! the browser has yet to load the grammars, or because its colouring ran out of time
//! (`crate::highlight`). The rows of a room are laid out anew only when something in it
//! changes, so the app itself sees to it that such a block is looked at again.

use super::App;

impl App {
    /// Called by the browser's shell after it installed the grammars.
    pub fn on_syntaxes_loaded(&mut self) {
        self.lay_out_again();
    }

    /// Has the open room laid out again while code in it was cut short for lack of time. That
    /// comes to an end: each block gets its colours or stays plain after a few tries, none
    /// waits long for another's, and a room is laid out again only so often.
    pub(super) fn code_colours_tick(&mut self) {
        let rev = self.timeline_rev;
        let asked = |rows: &mut crate::ui::RowCache| rows.asks_for_colours(rev);
        if crate::highlight::is_ready() && self.row_cache.as_mut().is_some_and(asked) {
            self.lay_out_again();
        }
    }

    /// The messages whose colours were not cut short keep their rows.
    fn lay_out_again(&mut self) {
        self.timeline_rev = self.timeline_rev.wrapping_add(1);
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;

    use super::*;

    /// Draws the app; the colour of the first letter of `code`.
    fn colour_of(app: &mut App, code: &str) -> Color {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        app.dirty = false;
        let buffer = terminal.backend().buffer();
        let area = buffer.area;
        for y in 0..area.height {
            let line: Vec<&str> = (0..area.width).map(|x| buffer[(x, y)].symbol()).collect();
            if let Some(byte) = line.concat().find(code) {
                let mut at = 0;
                for (x, symbol) in (0..area.width).zip(&line) {
                    if at == byte {
                        return buffer[(x, y)].fg;
                    }
                    at += symbol.len();
                }
            }
        }
        panic!("the code is not on the screen");
    }

    /// The demo with `code` as the open room's last message. No other test's: what one of
    /// them coloured is remembered.
    fn with_code(code: &str) -> App {
        let mut app = App::demo();
        let room = app.open_room_id().unwrap().to_owned();
        let room = app.rooms.iter_mut().find(|r| r.id == room).unwrap();
        let mut message = room.messages.last().unwrap().clone();
        message.id = "$code:example.org".into();
        message.body = code.into();
        message.html = Some(format!(
            "<pre><code class=\"language-rust\">{code}\n</code></pre>"
        ));
        room.messages.push(message);
        app.timeline_rev += 1;
        app
    }

    /// Nothing else happens in the room: no message comes, nobody presses a key.
    #[test]
    fn code_left_plain_for_lack_of_time_gets_its_colours_by_itself() {
        let code = "fn coloured_by_the_tick() {}";
        let mut app = with_code(code);
        let late = crate::highlight::OutOfTime::start();
        let plain = colour_of(&mut app, code);
        // Out of time again: it goes on trying.
        app.on_tick();
        assert!(app.dirty);
        assert_eq!(colour_of(&mut app, code), plain);
        drop(late);
        app.on_tick();
        assert!(app.dirty, "nothing has it drawn again");
        assert_ne!(colour_of(&mut app, code), plain);
        // Done: the room is not laid out again and again.
        let rev = app.timeline_rev;
        app.on_tick();
        assert_eq!(app.timeline_rev, rev);
    }

    /// The room list alone is on a phone's screen, or the browser's tab is hidden.
    #[test]
    fn a_room_out_of_sight_is_not_asked_for_again_and_again() {
        let code = "fn out_of_sight() {}";
        let mut app = with_code(code);
        let late = crate::highlight::OutOfTime::start();
        let plain = colour_of(&mut app, code);
        app.on_tick();
        let rev = app.timeline_rev;
        app.dirty = false;
        for _ in 0..3 {
            app.on_tick();
        }
        assert_eq!(app.timeline_rev, rev);
        assert!(!app.dirty);
        // In sight again, it goes on.
        drop(late);
        assert_ne!(colour_of(&mut app, code), plain);
    }

    /// Somebody's message holds more code than is ever done.
    #[test]
    fn a_room_that_is_never_done_is_laid_out_again_only_so_often() {
        let code = "fn never_done() {}";
        let mut app = with_code(code);
        let late = crate::highlight::OutOfTime::start();
        let plain = colour_of(&mut app, code);
        let rev = app.timeline_rev;
        let tries = u64::from(crate::ui::COLOUR_TRIES);
        for _ in 0..tries + 5 {
            app.on_tick();
            assert_eq!(colour_of(&mut app, code), plain);
        }
        assert_eq!(app.timeline_rev, rev + tries);
        // Something happens in the room: what can have its colours now has them.
        drop(late);
        app.timeline_rev += 1;
        assert_ne!(colour_of(&mut app, code), plain);
    }
}
