//! What a phone's Back closes when the page is asked: the keyboard first, then what is open in the
//! app.
//!
//! Android asks whoever came last. A keyboard that opens over a window gets Back before the page does,
//! and goes. But a window that opens while the keyboard is up already comes after it: then the page is
//! asked, and the window would go, with what was typed into it, from under a keyboard that stays. The
//! page cannot hand Back on. It can put the keyboard away itself, which goes when the text loses the
//! focus, and ask to be asked again.

use crate::viewport::KeyboardState;

/// What one Back closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closes {
    /// The phone's keyboard. The window stays, with all that was typed into it.
    Keyboard,
    /// What `Esc` closes.
    Window,
}

/// The phone's Back, from one press to the next.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Back {
    /// Which opening of the keyboard a Back was last spent on ([`KeyboardState::openings`]).
    spent_on: Option<u32>,
}

impl Back {
    /// What this one closes, by what the page knows of the keyboard now, and whether something has
    /// the focus that brings it up.
    ///
    /// The page knows the keyboard only by its own height, and may be wrong. So no opening of it
    /// takes more than one Back: the next one closes the window in any case. And without the focus in
    /// a text there is nothing to take it from.
    pub fn pressed(&mut self, keyboard: KeyboardState, in_text: bool) -> Closes {
        if !keyboard.open || !in_text || self.spent_on == Some(keyboard.openings) {
            return Closes::Window;
        }
        self.spent_on = Some(keyboard.openings);
        Closes::Keyboard
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::{HistoryAction, OverlayHistory};
    use crate::viewport::{KeyboardSample, KeyboardTracker, VisualViewportMetrics};

    const fn open(openings: u32) -> KeyboardState {
        KeyboardState {
            open: true,
            openings,
        }
    }

    const fn closed(openings: u32) -> KeyboardState {
        KeyboardState {
            open: false,
            openings,
        }
    }

    #[test]
    fn the_first_back_closes_the_keyboard_and_the_second_the_window() {
        let mut back = Back::default();
        assert_eq!(back.pressed(open(1), true), Closes::Keyboard);
        // At once, while the keyboard is on its way down, and later.
        let mut later = back;
        assert_eq!(back.pressed(open(1), false), Closes::Window);
        assert_eq!(later.pressed(closed(1), false), Closes::Window);
    }

    #[test]
    fn without_the_phones_keyboard_back_closes_the_window_at_once() {
        // The phone closed its keyboard itself, which leaves the focus in the text, or a real one
        // is used.
        assert_eq!(Back::default().pressed(closed(0), true), Closes::Window);
        assert_eq!(Back::default().pressed(closed(3), true), Closes::Window);
        // No text has the focus: what looks like a keyboard is none, or has gone already.
        assert_eq!(Back::default().pressed(open(1), false), Closes::Window);
    }

    #[test]
    fn a_keyboard_that_opens_again_gets_a_back_again() {
        let mut back = Back::default();
        for opening in 1..4 {
            assert_eq!(back.pressed(open(opening), true), Closes::Keyboard);
            assert_eq!(back.pressed(closed(opening), false), Closes::Window);
        }
    }

    /// The page takes its keyboard for open, and the text keeps the focus or got it back.
    #[test]
    fn a_keyboard_that_is_open_only_in_the_pages_opinion_takes_one_back_at_the_most() {
        let mut back = Back::default();
        assert_eq!(back.pressed(open(7), true), Closes::Keyboard);
        for _ in 0..3 {
            assert_eq!(back.pressed(open(7), true), Closes::Window);
        }
    }

    /// A page `height` pixels high, on a phone whose screen has 844.
    fn page(height: f64, text_focused: bool) -> KeyboardSample {
        KeyboardSample {
            layout_h: height,
            metrics: VisualViewportMetrics {
                width: 390.0,
                height,
                offset_top: 0.0,
                offset_left: 0.0,
                scale: 1.0,
            },
            text_focused,
            screen: Some((390.0, 844.0)),
            scroll_y: 0.0,
            at_ms: 0.0,
        }
    }

    /// As a phone goes through it, where the page is asked by way of the history.
    #[test]
    fn a_window_over_an_open_keyboard_stays_for_one_back_and_asks_for_the_next() {
        let (mut back, mut history) = (Back::default(), OverlayHistory::default());
        let mut keyboard = KeyboardTracker::new(false);
        keyboard.update(page(780.0, false));
        // The keyboard opens under the message box, then a window over both.
        keyboard.update(page(440.0, true));
        assert_eq!(history.sync(true), HistoryAction::PushSentinel);

        assert_eq!(history.on_popstate(false), HistoryAction::Back);
        assert_eq!(back.pressed(keyboard.state(), true), Closes::Keyboard);
        // The window is still open, so the page asks for the next Back as well.
        assert_eq!(history.sync(true), HistoryAction::PushSentinel);
        keyboard.update(page(780.0, false));

        assert_eq!(history.on_popstate(false), HistoryAction::Back);
        assert_eq!(back.pressed(keyboard.state(), false), Closes::Window);
        assert_eq!(history.sync(false), HistoryAction::None);
    }
}
