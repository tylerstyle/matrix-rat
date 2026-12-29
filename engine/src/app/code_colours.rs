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
    /// comes to an end: each block gets its colours or stays plain at its second try, and
    /// none waits long for another's.
    pub(super) fn code_colours_tick(&mut self) {
        let cut_short = (self.row_cache.as_ref()).is_some_and(crate::ui::RowCache::wants_colours);
        if cut_short && crate::highlight::is_ready() {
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

    /// Nothing else happens in the room: no message comes, nobody presses a key.
    #[test]
    fn code_left_plain_for_lack_of_time_gets_its_colours_by_itself() {
        // No other test's code: what one of them coloured is remembered.
        let code = "fn coloured_by_the_tick() {}";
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
}
