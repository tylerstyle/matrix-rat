//! Which of its fields and buttons a low window shows.
//!
//! A phone on its side has room for two or three of them above its keyboard. The one with the focus
//! is in sight, and with the keys the others come there as the focus goes to them. A finger has no
//! such key at hand: a swipe, or the wheel, brings them into sight and leaves the focus where it is.
//! There they stay, also while the window gets another height (the keyboard goes, there is news).
//!
//! The one with the focus comes back into sight by one rule: as another one gets it, and with
//! whatever the user does but scroll. Only the app's input knows what that is
//! ([`App::on_event`](crate::app::App::on_event), and a tap on a page's own text field), so nothing else
//! calls [`Controls::reveal`]. Nothing moves then that does not have to.
//!
//! Only one window is open, so there is one state for all of them ([`Controls`]). A window that has
//! not the room for all says as it is drawn what it has ([`Listed`]), and is told where to begin.

use super::to_show;

/// What a window has of fields and buttons, as it is drawn. Each has a row; buttons beside each
/// other are one.
pub struct Listed<'a> {
    /// What the window is called, or this page of it: another one begins where it wants to.
    pub window: &'a str,
    /// The one with the focus. `None`: it is none of these, or none has it while the window waits for
    /// an answer.
    pub focus: Option<usize>,
    /// Where it begins while the user has not scrolled in it.
    pub first: usize,
    /// How many of them have a row.
    pub rows: usize,
    pub total: usize,
}

/// The fields and buttons of the open window, and how far the user has scrolled them.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Controls {
    window: String,
    focus: Option<usize>,
    first: usize,
    rows: usize,
    total: usize,
    /// The user has scrolled in this window.
    is_scrolled: bool,
    /// And the one with the focus has not been asked for since.
    is_away: bool,
    /// It was in the last frame.
    is_drawn: bool,
}

/// (The name of a window may have that of a room in it.)
impl std::fmt::Debug for Controls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Controls")
            .field("focus", &self.focus)
            .field("first", &self.first)
            .field("rows", &self.rows)
            .field("total", &self.total)
            .field("is_scrolled", &self.is_scrolled)
            .field("is_away", &self.is_away)
            .field("is_drawn", &self.is_drawn)
            .finish_non_exhaustive()
    }
}

impl Controls {
    /// A frame is about to be drawn. Of a window that was not in the last one nothing is kept.
    pub fn frame_begins(&mut self) {
        if !std::mem::take(&mut self.is_drawn) {
            *self = Self::default();
        }
    }

    /// A window is being drawn. The first one that it is to show, if the user has scrolled in it.
    pub fn drawn(&mut self, now: &Listed) -> Option<usize> {
        if self.window != now.window {
            *self = Self {
                window: now.window.to_owned(),
                ..Self::default()
            };
        }
        self.is_away &= now.focus == self.focus;
        let was_at_end = self.first + self.rows >= self.total;
        self.focus = now.focus;
        self.rows = now.rows.max(1);
        self.total = now.total;
        self.is_drawn = true;
        let last = self.last();
        self.first = match now.focus {
            _ if !self.is_scrolled => now.first,
            _ if self.is_away && was_at_end => last,
            Some(focus) if !self.is_away => {
                to_show(self.first, focus..focus + 1, self.rows, self.total)
            }
            _ => self.first.min(last),
        };
        self.is_scrolled.then_some(self.first)
    }

    /// A swipe or the wheel, by so many rows: down with `rows` above 0. Whether it was for these:
    /// not where all of them are in sight, or the window has none.
    pub fn wheel(&mut self, rows: isize) -> bool {
        if !self.is_drawn || self.last() == 0 {
            return false;
        }
        let to = self.first.saturating_add_signed(rows).min(self.last());
        if to != self.first {
            self.first = to;
            (self.is_scrolled, self.is_away) = (true, true);
        }
        true
    }

    /// The one with the focus is to be in sight again: what the user did was for it, or may have been.
    pub fn reveal(&mut self) {
        self.is_away = false;
    }

    /// One above the one with the focus is taken away. That one keeps the focus, and is at another place
    /// from now on: no other one has got it.
    pub fn one_above_goes(&mut self) {
        self.focus = self.focus.map(|at| at.saturating_sub(1));
    }

    /// Whether the user has scrolled, and the one with the focus may be out of sight for that.
    pub fn is_away(&self) -> bool {
        self.is_scrolled && self.is_away
    }

    /// Where the first one stands at the top of the last rows.
    fn last(&self) -> usize {
        self.total.saturating_sub(self.rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Five of them, `rows` in sight, and the focus on this one.
    fn form(focus: usize, rows: usize) -> Listed<'static> {
        Listed {
            window: "New room",
            focus: Some(focus),
            first: to_show(0, focus..focus + 1, rows, 5),
            rows,
            total: 5,
        }
    }

    fn draw(controls: &mut Controls, now: &Listed) -> Option<usize> {
        controls.frame_begins();
        controls.drawn(now)
    }

    #[test]
    fn a_window_begins_where_it_wants_until_it_is_scrolled() {
        let mut controls = Controls::default();
        assert!(!controls.wheel(1), "nothing is drawn");
        assert_eq!(draw(&mut controls, &form(0, 3)), None);
        assert_eq!(draw(&mut controls, &form(4, 3)), None);
        assert!(controls.wheel(0));
        assert_eq!(draw(&mut controls, &form(4, 3)), None);
        assert!(controls.wheel(-1));
        assert_eq!(draw(&mut controls, &form(4, 3)), Some(1), "from there");
        // Where all have a row, a swipe is for something else.
        let mut controls = Controls::default();
        draw(&mut controls, &form(0, 5));
        assert!(!controls.wheel(1));
        assert_eq!(draw(&mut controls, &form(0, 5)), None);
    }

    #[test]
    fn the_one_with_the_focus_stays_away_as_one_above_it_goes() {
        let mut controls = Controls::default();
        draw(&mut controls, &form(3, 2));
        assert!(controls.wheel(-9));
        assert_eq!(draw(&mut controls, &form(3, 2)), Some(0));
        controls.one_above_goes();
        let less = |focus| Listed {
            total: 4,
            ..form(focus, 2)
        };
        assert_eq!(draw(&mut controls, &less(2)), Some(0));
        assert!(controls.is_away());
        // (And where another one gets it, that one is shown.)
        assert_eq!(draw(&mut controls, &less(3)), Some(2));
        assert!(!controls.is_away());
    }

    #[test]
    fn what_was_scrolled_into_sight_stays_there() {
        let mut controls = Controls::default();
        draw(&mut controls, &form(0, 4));
        assert!(controls.wheel(9));
        assert_eq!(draw(&mut controls, &form(0, 4)), Some(1));
        // There is news, and it takes a row.
        assert_eq!(draw(&mut controls, &form(0, 3)), Some(2));
        // The keyboard goes, and comes back.
        assert_eq!(draw(&mut controls, &form(0, 9)), Some(0));
        assert_eq!(draw(&mut controls, &form(0, 3)), Some(2));
        // (Not at the end, it stays at the first one.)
        controls.wheel(-1);
        assert_eq!(draw(&mut controls, &form(0, 3)), Some(1));
        assert_eq!(draw(&mut controls, &form(0, 2)), Some(1));
    }

    #[test]
    fn nothing_moves_while_none_has_the_focus() {
        let mut controls = Controls::default();
        draw(&mut controls, &form(0, 3));
        controls.wheel(9);
        assert_eq!(draw(&mut controls, &form(0, 3)), Some(2));
        // The button is pressed, and has the focus. It goes while the answer is waited for, and is
        // where it was with the answer.
        controls.reveal();
        assert_eq!(draw(&mut controls, &form(4, 3)), Some(2));
        let waits = |total| Listed {
            focus: None,
            total,
            ..form(0, 3)
        };
        assert_eq!(draw(&mut controls, &waits(4)), Some(1));
        assert_eq!(draw(&mut controls, &form(4, 3)), Some(2));
        // The focus goes to what is not among these: they stay. And as it comes back to one of
        // them, that one is in sight.
        assert_eq!(draw(&mut controls, &waits(5)), Some(2));
        controls.reveal();
        assert_eq!(draw(&mut controls, &waits(5)), Some(2));
        assert_eq!(draw(&mut controls, &form(0, 3)), Some(0));
        // Also where the user has scrolled meanwhile.
        draw(&mut controls, &waits(5));
        controls.wheel(9);
        assert_eq!(draw(&mut controls, &waits(5)), Some(2));
        assert_eq!(draw(&mut controls, &form(0, 3)), Some(0));
    }

    #[test]
    fn the_one_with_the_focus_comes_back_as_it_is_asked_for() {
        let scrolled = || {
            let mut controls = Controls::default();
            draw(&mut controls, &form(0, 2));
            controls.wheel(3);
            assert_eq!(draw(&mut controls, &form(0, 2)), Some(3));
            controls
        };
        // The user does something for it.
        let mut controls = scrolled();
        assert!(controls.is_away());
        controls.reveal();
        assert!(!controls.is_away());
        assert_eq!(draw(&mut controls, &form(0, 2)), Some(0));
        // Another one gets it: nothing moves if that is in sight.
        for (focus, first) in [(4, 3), (3, 3), (2, 2), (1, 1)] {
            assert_eq!(
                draw(&mut scrolled(), &form(focus, 2)),
                Some(first),
                "{focus}"
            );
        }
        // And the keys go on from there.
        let mut controls = scrolled();
        for (focus, first) in [(3, 3), (2, 2), (3, 2), (4, 3)] {
            assert_eq!(draw(&mut controls, &form(focus, 2)), Some(first));
        }
    }

    #[test]
    fn another_window_begins_anew() {
        let mut controls = Controls::default();
        draw(&mut controls, &form(0, 2));
        controls.wheel(3);
        let other = Listed {
            window: "New space",
            ..form(0, 2)
        };
        assert_eq!(draw(&mut controls, &other), None);
        // The same one, after a frame without it.
        controls.wheel(3);
        assert_eq!(draw(&mut controls, &other), Some(3));
        controls.frame_begins();
        controls.frame_begins();
        assert!(!controls.wheel(1));
        assert_eq!(controls.drawn(&other), None);
    }

    #[test]
    fn a_window_with_no_row_to_spare_shows_one_after_the_other() {
        let mut controls = Controls::default();
        draw(&mut controls, &form(0, 0));
        for first in [1, 2, 3, 4, 4] {
            controls.wheel(1);
            assert_eq!(draw(&mut controls, &form(0, 0)), Some(first));
        }
        // (And one with nothing in it has nothing to show.)
        let empty = Listed {
            focus: None,
            total: 0,
            ..form(0, 2)
        };
        assert_eq!(draw(&mut controls, &empty), Some(0));
        assert!(!controls.wheel(1));
    }

    #[test]
    fn the_name_of_a_window_is_not_printed() {
        let mut controls = Controls::default();
        let secret = Listed {
            window: "Leave Secret room?",
            ..form(0, 2)
        };
        draw(&mut controls, &secret);
        assert!(!format!("{controls:?}").contains("Secret"));
    }
}
