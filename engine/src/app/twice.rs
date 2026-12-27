//! What a click asks is answered by another click there, and not by the second one of a double
//! click, or of a finger that bounces: nobody has read the question yet by then. ([`super::held`]
//! has the same for the key that asked.)

use super::App;
use super::held::Window;
use crate::input::{MouseButton, MouseEvent, MouseEventKind};
use crate::manage::{Confirm, RoleChooser, SettingSubview};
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
    /// An entry of a menu.
    Entry(usize),
    Logout,
    /// The same on the login form. (What it says there moves the button away.)
    LogoutAtLogin,
    /// A keyword or an address to take away.
    Named(String),
    /// A saved message, by its room and its event.
    Saved(String, String),
    /// A room's button, or one about a person.
    Button(Confirm),
    /// The role that the last admin would get.
    LastAdmin(usize),
    /// The message written in the "New chat" window, to drop.
    Message,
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
}

impl Clicks {
    /// The session ended. What was asked then may name a room, a message or a keyword, and
    /// goes. The click itself stays: the second one of a double click still goes nowhere,
    /// on the login form too.
    pub(super) fn reset_session(&mut self) {
        let Self {
            last,
            // It names nothing.
            once_more: _,
        } = self;
        if let Some(click) = last {
            click.question = None;
        }
    }
}

impl App {
    /// The question that is open now in a window, for the same to be pressed again.
    pub(super) fn asks_again(&self) -> Option<Question> {
        let last_admin = |chooser: &Option<RoleChooser>| {
            let chooser = chooser.as_ref().filter(|it| it.confirm_last_admin)?;
            Some(Question::LastAdmin(chooser.selected))
        };
        match self.modal.as_ref()? {
            Modal::Menu(menu) => menu.armed.map(Question::Entry),
            Modal::Settings(menu) => menu.confirm_logout.then_some(Question::Logout),
            Modal::Keywords(popup) => popup.confirm.clone().map(Question::Named),
            Modal::Saved(_) => {
                let ((room, event), _) = self.bookmarks.confirm.clone()?;
                Some(Question::Saved(room, event))
            }
            Modal::UserInfo(popup) => {
                let button = popup.confirm.clone().map(Question::Button);
                button.or_else(|| last_admin(&popup.role_chooser))
            }
            Modal::RoomInfo(popup) => {
                if let Some(SettingSubview::Addresses {
                    confirm_delete: Some(address),
                    ..
                }) = &popup.setting_view
                {
                    return Some(Question::Named(address.clone()));
                }
                let button = popup.confirm.clone().map(Question::Button);
                button.or_else(|| last_admin(&popup.role_chooser))
            }
            Modal::New(form) => form.drop_asked.then_some(Question::Message),
            // (Where Esc showed the offer, the focus is elsewhere, and Esc takes it back.)
            Modal::Login(form) => {
                let asked = form.logout_offered && form.focus == LoginForm::LOGOUT_BUTTON;
                asked.then_some(Question::LogoutAtLogin)
            }
            // What these ask has a window or a page of its own (see [`super::held`]).
            Modal::Recovery(_)
            | Modal::Emoji(_)
            | Modal::QuickReact(_)
            | Modal::Verify(_)
            | Modal::Search(_)
            | Modal::Palette(_)
            | Modal::GlobalSearch(_)
            | Modal::OwnProfile(_)
            | Modal::Keybinds(_)
            | Modal::IgnoredUsers(_)
            | Modal::Report(_)
            | Modal::Pinned(_)
            | Modal::ReasonConfirm(_)
            | Modal::Sessions(_)
            | Modal::Keys(_)
            | Modal::PollForm(_)
            | Modal::PollVote(_)
            | Modal::Stickers(_)
            | Modal::Details(_)
            | Modal::Threads(_)
            | Modal::Identities(_)
            | Modal::Doctor(_)
            | Modal::CrashNote(_)
            | Modal::Collect(_)
            | Modal::Gallery(_)
            | Modal::Toast(_) => None,
        }
    }

    /// A notice asks to do the same once more, which a click may have done.
    pub(super) fn notice_asks_again(&mut self) {
        self.clicks.once_more = true;
    }

    /// Whether `mouse` is the second one of a double click whose first one asked something: it
    /// goes nowhere.
    pub(super) fn is_second_click(&self, mouse: &MouseEvent) -> bool {
        let Some(last) = &self.clicks.last else {
            return false;
        };
        if !is_click(mouse) || last.at.elapsed() >= GUARD {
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
        let on = self.hits.at(mouse.column, mouse.row);
        let on_the_bar = matches!(on, Some(HitId::KeyBar(_)));
        let (columns, rows) = match elsewhere && !on_the_bar {
            true => BESIDE,
            false => (0, 0),
        };
        let there =
            last.column.abs_diff(mouse.column) <= columns && last.row.abs_diff(mouse.row) <= rows;
        asked && (there || (on.is_some() && on == last.on))
    }

    /// Does what `mouse` does, and remembers a click with what was open before it.
    pub(super) fn take_mouse(&mut self, mouse: MouseEvent) {
        if !is_click(&mouse) {
            return self.on_mouse(mouse);
        }
        let click = Click {
            column: mouse.column,
            row: mouse.row,
            on: self.hits.at(mouse.column, mouse.row),
            at: Instant::now(),
            question: self.asks_again(),
            window: self.window_open(),
        };
        self.clicks.once_more = false;
        self.on_mouse(mouse);
        // (Only now: on the key bar the click was a key, too.)
        self.clicks.last = Some(click);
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

#[cfg(test)]
crate::app::fresh::fields!(Clicks { last, once_more });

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
        let mut popup = KeywordsPopup::new(Some((vec!["lunch".into()], 1)));
        popup.confirm = Some("lunch".into());
        app.modal = Some(Modal::Keywords(popup));
        app.take_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        let asked = |app: &App| {
            let click = app.clicks.last.as_ref()?;
            Some(click.question == Some(Question::Named("lunch".into())))
        };
        assert_eq!(asked(&app), Some(true));
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        assert_eq!(asked(&app), Some(false));
    }
}
