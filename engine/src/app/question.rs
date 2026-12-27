//! What asks to be pressed again before it does what cannot be taken back: a row or a button of
//! a window, an entry of a menu.
//!
//! The app has one such question at most, and always in the window that is open. Whoever is
//! pressed says so to [`Asking::press`], and does its thing only when that was the answer. It is
//! one only once a frame has had the question on the screen in full: what nobody can have read,
//! nobody has answered. So drawing a question and saying that it is there
//! ([`Asking::is_shown`]) belong together, and one that is not drawn is gone with the next frame.
//!
//! What a notice asks ("Again removes it and its reminder", quitting, a large file) is none of
//! these: it has no row or button, and may be asked where no window is open.

use super::held::Window;
use crate::manage::Confirm;
use crate::menu::Run;
use crate::modal::{Modal, Setting};
use crate::time::Instant;
use crate::verify::GUARD;

/// What is asked about, by what it is, not by where it stands.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum About {
    /// An entry of a menu.
    Entry(Run),
    /// The logout in the settings.
    Logout,
    /// The logout on the login form.
    LogoutAtLogin,
    /// A row or a button about a room or a person.
    Row(Confirm),
    /// A local address to delete.
    Address(String),
    /// The role that the last admin would get.
    LastAdmin { user_id: String, level: i64 },
    /// A keyword to remove.
    Keyword(String),
    /// The message written in the "New chat" window, to drop.
    Message,
}

/// Hand-written: the ids, addresses and keywords stay out of logs.
impl std::fmt::Debug for About {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Entry(_) => "About::Entry",
            Self::Logout => "About::Logout",
            Self::LogoutAtLogin => "About::LogoutAtLogin",
            Self::Row(row) => return write!(f, "About::Row({row:?})"),
            Self::Address(_) => "About::Address",
            Self::LastAdmin { .. } => "About::LastAdmin",
            Self::Keyword(_) => "About::Keyword",
            Self::Message => "About::Message",
        })
    }
}

impl About {
    /// Whether that is what the window has highlighted: a question about anything else is not
    /// one that the next press there would be meant for.
    pub(super) fn stands_in(&self, modal: &Modal) -> bool {
        match (self, modal) {
            (Self::Entry(run), Modal::Menu(menu)) => menu.run_at(menu.selected) == Some(*run),
            (Self::Logout, Modal::Settings(menu)) => menu.current() == Setting::Logout,
            // The other windows keep their questions themselves.
            _ => false,
        }
    }
}

/// How a question came to be asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum By {
    /// By a press on what asks, in the window.
    Press,
    /// By a press elsewhere, which opened the window with its question.
    Outside,
    /// By nobody's press: the server answered, or the question has come to say something else.
    Itself,
}

/// What became of a press on something that asks first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pressed {
    /// It asks now, and did not before.
    Asks,
    /// Nothing: it asks already, and this was no answer; or the key is held down.
    Waits,
    /// It was the answer.
    Yes,
}

struct Question {
    about: About,
    window: Window,
    by: By,
    /// Since when it is on the screen, in full. `None`: no frame was drawn since it was asked.
    shown: Option<Instant>,
}

/// Hand-written, for the window: only what is asked, how it came and whether it can be read.
impl std::fmt::Debug for Question {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Question")
            .field("about", &self.about)
            .field("by", &self.by)
            .field("shown", &self.shown.is_some())
            .finish_non_exhaustive()
    }
}

impl Question {
    /// Whether it has been on the screen for a moment ([`GUARD`]). One that the user asked for
    /// needs none: they know what they pressed.
    fn has_rested(&self) -> bool {
        let long_enough = |at: Instant| self.by == By::Press || at.elapsed() >= GUARD;
        self.shown.is_some_and(long_enough)
    }
}

/// The question that is open, if one is.
#[derive(Debug, Default)]
pub(super) struct Asking {
    open: Option<Question>,
    /// The frame that is being drawn has it on the screen, in full.
    in_frame: bool,
}

impl Asking {
    pub(super) fn about(&self) -> Option<&About> {
        self.open.as_ref().map(|question| &question.about)
    }

    /// `about` was pressed in `window`; `held`: by a key that is held down, which neither asks
    /// nor answers. A press that is no answer leaves the question as it is: it is asked no
    /// later than it was, and by nobody else.
    #[must_use]
    pub(super) fn press(&mut self, about: About, window: Window, held: bool) -> Pressed {
        if held {
            return Pressed::Waits;
        }
        match &self.open {
            Some(open) if open.about == about && open.window == window => {
                if !open.has_rested() {
                    return Pressed::Waits;
                }
                self.open = None;
                Pressed::Yes
            }
            _ => {
                self.ask(about, window, By::Press);
                Pressed::Asks
            }
        }
    }

    /// Opens a question, in place of any other. One about the same that is open already stays
    /// as it is.
    pub(super) fn ask(&mut self, about: About, window: Window, by: By) {
        let same = |open: &Question| open.about == about && open.window == window;
        if !self.open.as_ref().is_some_and(same) {
            self.open = Some(Question {
                about,
                window,
                by,
                shown: None,
            });
        }
    }

    pub(super) fn withdraw(&mut self) {
        self.open = None;
    }

    /// The open question says more than it did: nobody has read that yet.
    pub(super) fn says_more(&mut self) {
        if let Some(open) = &mut self.open {
            open.by = By::Itself;
            open.shown = None;
        }
    }

    /// For what draws the question: it is on the screen, with what to press for an answer.
    pub(super) fn is_shown(&mut self) {
        self.in_frame = true;
    }

    /// A frame was drawn. A question that is not in it is over: whoever presses there again
    /// presses for the first time, as far as they can tell.
    pub(super) fn frame_done(&mut self) {
        if !std::mem::take(&mut self.in_frame) {
            self.open = None;
        }
        if let Some(open) = &mut self.open {
            open.shown.get_or_insert_with(Instant::now);
        }
    }

    /// Whether the window that is open came with a question, just now: a press there was still
    /// meant for what opened it.
    pub(super) fn opened_the_window(&self) -> bool {
        let just = |open: &Question| open.by == By::Outside && !open.has_rested();
        self.open.as_ref().is_some_and(just)
    }

    /// The question is over where `window` is another one, or another page of it, than it was
    /// asked in, or where what it is about does not `stand` there any more.
    pub(super) fn check(&mut self, window: Option<Window>, stands: impl FnOnce(&About) -> bool) {
        self.open = self
            .open
            .take()
            .filter(|open| Some(open.window) == window && stands(&open.about));
    }
}

/// What the tests and the fuzzers ask of the windows that keep their questions themselves, each
/// in a field of its own.
#[cfg(any(test, feature = "fuzzing"))]
mod kept_by_windows {
    use super::About;
    use crate::app::App;
    use crate::manage::{RoleChooser, SettingSubview};
    use crate::modal::Modal;

    impl App {
        /// What the open window asks. (It is an error to ask this where none is open: there a
        /// question has gone with its window.)
        pub(crate) fn window_asks(&self) -> Option<About> {
            let last_admin = |chooser: &Option<RoleChooser>| {
                let chooser = chooser.as_ref().filter(|it| it.confirm_last_admin)?;
                let (level, _) = chooser.chosen()?;
                let user_id = chooser.user_id.clone();
                Some(About::LastAdmin { user_id, level })
            };
            match self.modal.as_ref().expect("a window is open") {
                Modal::Menu(menu) => menu.run_at(menu.armed?).map(About::Entry),
                Modal::Settings(menu) => menu.confirm_logout.then_some(About::Logout),
                Modal::Login(form) => form.logout_offered.then_some(About::LogoutAtLogin),
                Modal::Keywords(popup) => popup.confirm.clone().map(About::Keyword),
                Modal::New(form) => form.drop_asked.then_some(About::Message),
                Modal::UserInfo(popup) => {
                    let row = popup.confirm.clone().map(About::Row);
                    row.or_else(|| last_admin(&popup.role_chooser))
                }
                Modal::RoomInfo(info) => {
                    if let Some(SettingSubview::Addresses { confirm_delete, .. }) =
                        &info.setting_view
                    {
                        return confirm_delete.clone().map(About::Address);
                    }
                    let row = info.confirm.clone().map(About::Row);
                    row.or_else(|| last_admin(&info.role_chooser))
                }
                other => panic!("{other:?} asks nothing"),
            }
        }

        /// The open window asks this, or nothing any more, whatever asked it or answered.
        pub(crate) fn set_window_asks(&mut self, about: Option<About>) {
            let modal = self.modal.as_mut().expect("a window is open");
            match (modal, about) {
                (Modal::Settings(menu), None) => menu.confirm_logout = false,
                (Modal::Settings(menu), Some(About::Logout)) => menu.confirm_logout = true,
                (Modal::Login(form), None) => form.logout_offered = false,
                (Modal::Login(form), Some(About::LogoutAtLogin)) => form.logout_offered = true,
                (Modal::Keywords(popup), Some(About::Keyword(word))) => popup.confirm = Some(word),
                (Modal::New(form), Some(About::Message)) => form.drop_asked = true,
                (Modal::UserInfo(popup), Some(About::Row(row))) => popup.confirm = Some(row),
                (Modal::RoomInfo(info), Some(About::Row(row))) => info.confirm = Some(row),
                (Modal::RoomInfo(info), Some(About::Address(address))) => {
                    let Some(SettingSubview::Addresses { confirm_delete, .. }) =
                        &mut info.setting_view
                    else {
                        panic!("no addresses are shown");
                    };
                    *confirm_delete = Some(address);
                }
                (modal, about) => panic!("{modal:?} does not ask {about:?}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::action::Action;
    use crate::app::App;
    use crate::menu::{Anchor, Item, Menu, Target};
    use crate::modal::SettingsMenu;
    use crate::platform::Platform;
    use crate::time::given::GivenClock;

    /// The settings opened twice: two windows, however alike they are.
    fn windows() -> [Window; 2] {
        let mut app = App::demo();
        [(); 2].map(|()| {
            app.open_modal(Modal::Settings(settings(Setting::Logout)));
            app.window_open().unwrap()
        })
    }

    fn settings(at: Setting) -> SettingsMenu {
        SettingsMenu::select_on(at, false, Platform::Terminal)
    }

    /// A frame with the question in it, in full.
    fn shows(asking: &mut Asking) {
        asking.is_shown();
        asking.frame_done();
    }

    fn row(user_id: &str) -> About {
        About::Row(Confirm::Remove(user_id.into()))
    }

    const HELD: bool = true;
    const PRESSED: bool = false;

    #[test]
    fn a_press_asks_and_the_next_one_is_the_answer() {
        let _clock = GivenClock::start();
        let [window, _] = windows();
        let mut asking = Asking::default();
        assert_eq!(asking.about(), None);
        assert_eq!(asking.press(About::Logout, window, PRESSED), Pressed::Asks);
        assert_eq!(asking.about(), Some(&About::Logout));
        shows(&mut asking);
        // No time has to pass: whoever pressed here knows what they are asked.
        assert_eq!(asking.press(About::Logout, window, PRESSED), Pressed::Yes);
        // It was answered once.
        assert_eq!(asking.about(), None);
        assert_eq!(asking.press(About::Logout, window, PRESSED), Pressed::Asks);
    }

    /// Two presses that come before anything is drawn, as from the queue of a slow terminal.
    #[test]
    fn nobody_answers_what_no_frame_has_shown() {
        let clock = GivenClock::start();
        let [window, _] = windows();
        let mut asking = Asking::default();
        assert_eq!(asking.press(About::Logout, window, PRESSED), Pressed::Asks);
        for _ in 0..3 {
            clock.pass(GUARD);
            assert_eq!(asking.press(About::Logout, window, PRESSED), Pressed::Waits);
            // It waits for its frame, whatever else happens meanwhile.
            asking.check(Some(window), |_| true);
            assert_eq!(asking.about(), Some(&About::Logout));
        }
        shows(&mut asking);
        assert_eq!(asking.press(About::Logout, window, PRESSED), Pressed::Yes);
    }

    /// Its window became too small, or something else is drawn over it.
    #[test]
    fn a_question_that_a_frame_does_not_show_is_over() {
        let [window, _] = windows();
        for shown_before in [false, true] {
            let mut asking = Asking::default();
            asking.ask(About::Logout, window, By::Press);
            if shown_before {
                shows(&mut asking);
            }
            asking.frame_done();
            assert_eq!(asking.about(), None);
            // There is room for it again: that does not bring it back.
            shows(&mut asking);
            assert_eq!(asking.press(About::Logout, window, PRESSED), Pressed::Asks);
        }
    }

    #[test]
    fn a_key_that_is_held_down_asks_once_and_never_answers() {
        const REPEATS: Duration = Duration::from_millis(40);
        let clock = GivenClock::start();
        let [window, _] = windows();
        // (Where no frame has room for the question it does not ask anew either.)
        for room in [true, false] {
            let mut asking = Asking::default();
            let mut asked = 0;
            let mut held = PRESSED;
            for _ in 0..75 {
                match asking.press(About::Logout, window, held) {
                    Pressed::Asks => asked += 1,
                    Pressed::Waits => {}
                    Pressed::Yes => panic!("a held key answered"),
                }
                held = HELD;
                if room {
                    asking.is_shown();
                }
                asking.frame_done();
                clock.pass(REPEATS);
            }
            assert_eq!(asked, 1);
            // Let go of, and pressed again.
            let then = if room { Pressed::Yes } else { Pressed::Asks };
            assert_eq!(asking.press(About::Logout, window, PRESSED), then);
        }
    }

    /// What came by itself, or from outside of the window, is answered once it was on the
    /// screen for a moment. Pressing meanwhile does not make that longer.
    #[test]
    fn what_nobody_asked_for_here_has_a_moment_to_be_read() {
        let clock = GivenClock::start();
        let [window, _] = windows();
        for by in [By::Outside, By::Itself] {
            let mut asking = Asking::default();
            asking.ask(row("@bob:example.org"), window, by);
            // (Not from when it was asked: the frame may take its time.)
            clock.pass(GUARD);
            assert_eq!(asking.opened_the_window(), by == By::Outside);
            shows(&mut asking);
            for _ in 0..7 {
                let pressed = asking.press(row("@bob:example.org"), window, PRESSED);
                assert_eq!(pressed, Pressed::Waits, "{by:?}");
                assert_eq!(asking.opened_the_window(), by == By::Outside);
                clock.pass(GUARD / 7);
                shows(&mut asking);
            }
            clock.pass(Duration::from_millis(1));
            assert!(!asking.opened_the_window());
            let pressed = asking.press(row("@bob:example.org"), window, PRESSED);
            assert_eq!(pressed, Pressed::Yes, "{by:?}");
        }
    }

    /// The server answers twice, or whoever pressed here has asked the same already.
    #[test]
    fn asking_the_same_once_more_changes_nothing() {
        let clock = GivenClock::start();
        let [window, _] = windows();
        for first in [By::Press, By::Itself] {
            let mut asking = Asking::default();
            asking.ask(About::Logout, window, first);
            shows(&mut asking);
            clock.pass(GUARD);
            asking.ask(About::Logout, window, By::Outside);
            assert!(!asking.opened_the_window());
            let pressed = asking.press(About::Logout, window, PRESSED);
            assert_eq!(pressed, Pressed::Yes, "{first:?}");
        }
    }

    #[test]
    fn a_question_that_comes_to_say_more_has_to_be_read_again() {
        let clock = GivenClock::start();
        let [window, _] = windows();
        let mut asking = Asking::default();
        // (Nothing is asked: there is nothing to say more.)
        asking.says_more();
        assert_eq!(asking.press(About::Logout, window, PRESSED), Pressed::Asks);
        shows(&mut asking);
        clock.pass(GUARD);
        asking.says_more();
        assert_eq!(asking.press(About::Logout, window, PRESSED), Pressed::Waits);
        shows(&mut asking);
        assert_eq!(asking.press(About::Logout, window, PRESSED), Pressed::Waits);
        clock.pass(GUARD);
        assert_eq!(asking.press(About::Logout, window, PRESSED), Pressed::Yes);
    }

    #[test]
    fn a_question_about_something_else_takes_the_place_of_the_open_one() {
        let [window, _] = windows();
        let mut asking = Asking::default();
        for user_id in ["@bob:example.org", "@carol:example.org"] {
            assert_eq!(asking.press(row(user_id), window, PRESSED), Pressed::Asks);
            assert_eq!(asking.about(), Some(&row(user_id)));
            shows(&mut asking);
        }
        let ignore = About::Row(Confirm::Ignore("@carol:example.org".into()));
        assert_eq!(asking.press(ignore, window, PRESSED), Pressed::Asks);
        asking.withdraw();
        assert_eq!(asking.about(), None);
    }

    #[test]
    fn a_question_is_over_with_its_window_and_with_what_it_is_about() {
        let [window, other] = windows();
        assert!(window != other);
        let gone: [(Option<Window>, bool); 3] =
            [(None, true), (Some(other), true), (Some(window), false)];
        for (open, stands) in gone {
            let mut asking = Asking::default();
            asking.ask(About::Logout, window, By::Press);
            shows(&mut asking);
            asking.check(Some(window), |about| *about == About::Logout);
            assert_eq!(asking.about(), Some(&About::Logout));
            asking.check(open, |_| stands);
            assert_eq!(asking.about(), None);
        }
        // Also where nothing looked in between.
        let mut asking = Asking::default();
        asking.ask(About::Logout, window, By::Press);
        shows(&mut asking);
        assert_eq!(asking.press(About::Logout, other, PRESSED), Pressed::Asks);
    }

    #[test]
    fn a_question_is_about_what_is_highlighted() {
        let delete = Run::Do(Action::Delete);
        let items = vec![
            Item::new("Reply", "", Run::Do(Action::Reply)),
            Item::new("Delete", "", delete),
        ];
        let target = Target::Room {
            id: "!rats:example.org".into(),
            kind: crate::model::RoomKind::Room,
        };
        let mut menu = Menu::new(target, "", items, Anchor::at(0, 0)).unwrap();
        for (selected, stands) in [(0, false), (1, true)] {
            menu.selected = selected;
            let menu = Modal::Menu(menu.clone());
            assert_eq!(About::Entry(delete).stands_in(&menu), stands);
            assert!(!About::Logout.stands_in(&menu));
        }
        for (at, stands) in [(Setting::Logout, true), (Setting::Theme, false)] {
            let settings = Modal::Settings(settings(at));
            assert_eq!(About::Logout.stands_in(&settings), stands);
            assert!(!About::Entry(delete).stands_in(&settings));
        }
    }

    #[test]
    fn the_debug_output_of_a_question_names_nobody() {
        let [window, _] = windows();
        let secret = || "secret-name".to_owned();
        for about in [
            row("@secret-name:example.org"),
            About::Address(secret()),
            About::Keyword(secret()),
            About::LastAdmin {
                user_id: secret(),
                level: 50,
            },
        ] {
            let mut asking = Asking::default();
            asking.ask(about, window, By::Press);
            let shown = format!("{asking:?}");
            assert!(shown.contains("About::"), "{shown}");
            assert!(!shown.contains("secret"), "{shown}");
        }
    }
}
