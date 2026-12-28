//! What a click asks is answered by another click there, and not by the second one of a double
//! click, or of a finger that bounces: nobody has read the question yet by then. ([`super::held`]
//! has the same for the key that asked.)

use super::App;
use super::held::Window;
use super::question::About;
use crate::input::{InputEvent, MouseButton, MouseEvent, MouseEventKind};
use crate::keybar::BarKey;
use crate::modal::{LoginForm, Modal};
use crate::time::Instant;
use crate::ui::hit::HitId;
use crate::verify::GUARD;

/// How far from the first click the second one of a double click is at most, in columns and
/// rows, where another window has opened under the pointer.
const BESIDE: (u16, u16) = (4, 1);

/// What was pressed once in the open window and asks to be pressed again: another of the
/// same window is another question.
#[derive(PartialEq, Eq)]
pub(super) enum Question {
    /// A row, a button or an entry of a menu.
    Row(About),
    /// A saved message, by its room and its event.
    Saved(String, String),
}

/// The last click: where it was, on what, and when; and what was open before it.
struct Click {
    column: u16,
    row: u16,
    on: Option<HitId>,
    at: Instant,
    question: Option<Question>,
    window: Option<Window>,
}

/// What the clicks of the user asked.
#[derive(Default)]
pub(super) struct Clicks {
    last: Option<Click>,
    /// A notice asks to do the same once more, since that click.
    once_more: bool,
    /// It was on the key bar, and the key that it stands for is still to come.
    is_a_key: bool,
}

impl Clicks {
    /// The session ended. What was asked then may name a room, a message or a keyword, and
    /// goes. The click itself stays: the second one of a double click still goes nowhere,
    /// on the login form too.
    pub(super) fn reset_session(&mut self) {
        let Self {
            last,
            // They name nothing.
            once_more: _,
            is_a_key: _,
        } = self;
        if let Some(click) = last {
            click.question = None;
        }
    }
}

impl App {
    /// The question that is open now in a window, for the same to be pressed again. (What has a
    /// window or a page of its own is none: see [`super::held`].)
    pub(super) fn asks_again(&self) -> Option<Question> {
        if matches!(self.modal, Some(Modal::Saved(_))) {
            let ((room, event), _) = self.bookmarks.confirm.clone()?;
            return Some(Question::Saved(room, event));
        }
        // (Where Esc asked at the login, the focus is elsewhere, and Esc takes it back. What it
        // says moves the button away.)
        let elsewhere = |form: &LoginForm| form.focus != LoginForm::LOGOUT_BUTTON;
        if matches!(&self.modal, Some(Modal::Login(form)) if elsewhere(form)) {
            return None;
        }
        self.question().cloned().map(Question::Row)
    }

    /// A notice asks to do the same once more, which a click may have done.
    pub(super) fn notice_asks_again(&mut self) {
        self.clicks.once_more = true;
    }

    /// Whether `mouse` is the second one of a double click whose first one asked something: it
    /// goes nowhere.
    pub(super) fn is_second_click(&self, mouse: &MouseEvent) -> bool {
        is_click(mouse) && self.is_second_at(mouse.column, mouse.row)
    }

    /// The same for a tap on `key` of the key bar, which the page brings as the key it stands
    /// for ([`Self::press_bar_key`]).
    pub(super) fn is_second_tap(&self, key: BarKey) -> bool {
        let at = self.hits.rect_of(HitId::KeyBar(key));
        at.is_some_and(|at| self.is_second_at(at.x, at.y))
    }

    fn is_second_at(&self, column: u16, row: u16) -> bool {
        let Some(last) = &self.clicks.last else {
            return false;
        };
        if last.at.elapsed() >= GUARD {
            return false;
        }
        // At what was clicked, or in a notice; or else in a window or on a page that opened.
        let question = self.asks_again();
        let elsewhere = self.window_open() != last.window;
        let asked = self.clicks.once_more
            || (question.is_some() && question != last.question)
            || (elsewhere && self.enter_settles());
        // On the same button, however long it is, or in the same cell if there is another one
        // now. Where another window has opened nothing is as it was, and the finger may have
        // moved a little. (But for the key bar, which stays: another key there is meant.)
        let on = self.hits.at(column, row);
        let on_the_bar = matches!(on, Some(HitId::KeyBar(_)));
        let (columns, rows) = match elsewhere && !on_the_bar {
            true => BESIDE,
            false => (0, 0),
        };
        let there = last.column.abs_diff(column) <= columns && last.row.abs_diff(row) <= rows;
        asked && (there || (on.is_some() && on == last.on))
    }

    /// Does what `mouse` does, and remembers a click with what was open before it.
    pub(super) fn take_mouse(&mut self, mouse: MouseEvent) {
        if !is_click(&mouse) {
            return self.on_mouse(mouse);
        }
        let click = self.click_at(mouse.column, mouse.row);
        self.clicks.once_more = false;
        self.on_mouse(mouse);
        // (Only now: on the key bar the click was a key, too.)
        self.clicks.last = Some(click);
    }

    fn click_at(&self, column: u16, row: u16) -> Click {
        Click {
            column,
            row,
            on: self.hits.at(column, row),
            at: Instant::now(),
            question: self.asks_again(),
            window: self.window_open(),
        }
    }

    /// Remembers a tap on `key` of the key bar as the click it is, `is_a_key` if the key that it
    /// stands for comes now.
    pub(super) fn note_bar_tap(&mut self, key: BarKey, is_a_key: bool) {
        let at = self.hits.rect_of(HitId::KeyBar(key));
        self.clicks.last = at.map(|at| self.click_at(at.x, at.y));
        self.clicks.once_more = false;
        self.clicks.is_a_key = is_a_key;
    }

    /// Whether `event` is the key that the last tap on the key bar stands for. To be asked of
    /// each, also of one that goes nowhere: the next key is another one.
    pub(super) fn is_bar_tap(&mut self, event: &InputEvent) -> bool {
        matches!(event, InputEvent::Key(_)) && std::mem::take(&mut self.clicks.is_a_key)
    }

    /// A key was pressed: the next click is no second one of a double click.
    pub(super) fn key_between_clicks(&mut self) {
        self.clicks.last = None;
    }

    /// For the tests: the next click comes right after the one that asked.
    #[cfg(test)]
    pub(crate) fn click_right_after(&mut self) {
        if let Some(last) = &mut self.clicks.last {
            last.at = Instant::now();
        }
    }

    /// For the tests, where no time passes: the next click is no second one of a double click.
    #[cfg(test)]
    pub(crate) fn clicks_apart(&mut self) {
        self.clicks.last = None;
    }
}

fn is_click(mouse: &MouseEvent) -> bool {
    mouse.kind == MouseEventKind::Down(MouseButton::Left)
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(Clicks {
    last,
    once_more,
    is_a_key
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::KeyModifiers;
    use crate::keywords::KeywordsPopup;
    use crate::matrix::MatrixEvent;

    /// What the last click was asked may name a room, a message or a keyword of the account:
    /// that goes with the session. That there was a click is known on the login form, too.
    #[test]
    fn what_the_last_click_was_asked_goes_with_the_session() {
        let mut app = App::demo();
        let popup = KeywordsPopup::new(Some((vec!["lunch".into()], 1)));
        app.modal = Some(Modal::Keywords(popup));
        app.set_window_asks(Some(About::Keyword("lunch".into())));
        app.take_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        let asked = |app: &App| {
            let click = app.clicks.last.as_ref()?;
            Some(click.question == Some(Question::Row(About::Keyword("lunch".into()))))
        };
        assert_eq!(asked(&app), Some(true));
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert_eq!(asked(&app), Some(false));
    }
}
