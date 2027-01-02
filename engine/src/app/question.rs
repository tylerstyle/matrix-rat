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

use std::hash::{DefaultHasher, Hash, Hasher};

use super::App;
use super::held::Window;
use super::typed::Input;
use crate::manage::{Confirm, OnTop, RoleAsks, RoleChooser};
use crate::menu::Run;
use crate::modal::{Modal, Setting};
use crate::time::Instant;
use crate::verify::GUARD;

/// Why nothing comes of a press on what asks first, where its window cannot ask.
pub(super) const NO_ROOM: &str = "No room to ask: enlarge the window";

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
    /// A role for somebody else that makes them an admin, or that we cannot take back.
    Raise {
        user_id: String,
        level: i64,
        for_good: bool,
    },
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
            Self::Raise { .. } => "About::Raise",
            Self::Keyword(_) => "About::Keyword",
            Self::Message => "About::Message",
        })
    }
}

impl About {
    /// What the list of roles asks before it gives the one that is chosen.
    pub(super) fn of_role(list: &RoleChooser) -> Option<Self> {
        let (level, _) = list.chosen()?;
        let user_id = list.user_id.clone();
        Some(match list.asks(level)? {
            RoleAsks::LastAdmin => Self::LastAdmin { user_id, level },
            RoleAsks::Raises { for_good } => Self::Raise {
                user_id,
                level,
                for_good,
            },
        })
    }

    /// Whether that is what the open window has highlighted: a question about anything else is
    /// not one that the next press there would be meant for.
    fn stands_in(&self, app: &App) -> bool {
        // (Of a role: the same words, too, which say whether it is for good.)
        let role = |on_top: &OnTop| {
            let asks = on_top.roles().and_then(Self::of_role);
            asks.as_ref() == Some(self)
        };
        // Somebody who is ignored is not asked about being ignored, nor the other way round.
        let holds = |question: &Confirm| match question {
            Confirm::Ignore(user_id) => !app.ignored_users.contains(user_id),
            Confirm::Unignore(user_id) => app.ignored_users.contains(user_id),
            Confirm::Leave
            | Confirm::NewChat(_)
            | Confirm::Remove(_)
            | Confirm::Unban(_)
            | Confirm::DeclineKnock(_)
            | Confirm::RemoveFromSpace(_)
            | Confirm::RemoveChild(_) => true,
        };
        let window = app.modal.as_ref();
        match self {
            Self::Entry(run) => matches!(window, Some(Modal::Menu(menu))
                if menu.run_at(menu.selected) == Some(*run)),
            Self::Logout => matches!(window, Some(Modal::Settings(menu))
                if menu.current() == Setting::Logout),
            Self::LogoutAtLogin => {
                matches!(window, Some(Modal::Login(_))) && app.login_has_logout()
            }
            Self::Row(question) => {
                holds(question)
                    && match window {
                        Some(Modal::RoomInfo(info)) => info.question_stands(question),
                        Some(Modal::UserInfo(popup)) => {
                            let ctx = app.user_info_ctx(&popup.user_id);
                            popup.question_stands(question, &ctx)
                        }
                        _ => false,
                    }
            }
            Self::Address(address) => {
                matches!(window, Some(Modal::RoomInfo(info)) if info.may_delete(address))
            }
            Self::LastAdmin { .. } | Self::Raise { .. } => match window {
                Some(Modal::RoomInfo(info)) => info.busy.is_none() && role(&info.on_top),
                Some(Modal::UserInfo(popup)) => popup.busy.is_none() && role(&popup.on_top),
                _ => false,
            },
            Self::Keyword(word) => {
                matches!(window, Some(Modal::Keywords(popup)) if popup.question_stands(word))
            }
            Self::Message => matches!(window, Some(Modal::New(_))) && app.message_written(),
        }
    }
}

/// Where something is asked: the window, and what is typed there and at what. Whoever types on
/// has turned to something else than the question, by a key, the clipboard or the field of the
/// page; and so has who goes on to another field or button. (What is typed at the login is a
/// password, and in no number here: see [`App::question_used`].)
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Here {
    window: Window,
    /// A number for it, so that no text is kept.
    typed: u64,
}

/// How a question came to be asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum By {
    /// By a press on what asks, in the window.
    Press,
    /// By a press elsewhere, which opened the window with its question.
    Outside,
    /// By nobody's press: the server answered, or a yes has come to lose something else.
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
    here: Here,
    by: By,
    /// Since when it is on the screen, in full. `None`: no frame was drawn since it was asked.
    shown: Option<Instant>,
    /// What it says is lost, as the user may have read it.
    losses: Option<String>,
    /// The same in few words, for a window with little room.
    losses_in_short: Option<String>,
}

/// Hand-written, for the place and the texts: only what is asked, how it came and whether it
/// can be read.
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
    /// The input that the app is at is of a key that is held down.
    pub(super) by_held_key: bool,
    /// The input that the app is at leaves the question open: it asked it, or was a press on what
    /// asks, whatever came of that; or it is a key that is held down and goes nowhere.
    pub(super) stays: bool,
}

impl Asking {
    pub(super) fn about(&self) -> Option<&About> {
        self.open.as_ref().map(|question| &question.about)
    }

    /// `about` was pressed `here`. A key that is held down neither asks nor answers. A
    /// press that is no answer leaves the question as it is: it is asked no later than it was,
    /// and by nobody else.
    #[must_use]
    pub(super) fn press(&mut self, about: About, here: Here) -> Pressed {
        self.stays = true;
        if self.by_held_key {
            return Pressed::Waits;
        }
        match &self.open {
            Some(open) if open.about == about && open.here == here => {
                if !open.has_rested() {
                    return Pressed::Waits;
                }
                self.open = None;
                Pressed::Yes
            }
            _ => {
                self.ask(about, here, By::Press);
                Pressed::Asks
            }
        }
    }

    /// Opens a question, in place of any other. One about the same that is open already stays
    /// as it is.
    pub(super) fn ask(&mut self, about: About, here: Here, by: By) {
        let same = |open: &Question| open.about == about && open.here == here;
        if !self.open.as_ref().is_some_and(same) {
            self.open = Some(Question {
                about,
                here,
                by,
                shown: None,
                losses: None,
                losses_in_short: None,
            });
        }
    }

    pub(super) fn withdraw(&mut self) {
        self.open = None;
    }

    /// What the open question says is lost by a yes. Where that has become something else,
    /// nobody has read it yet; where nothing is lost any more, there is nothing to read, and
    /// what comes to be lost after that is news. `in_short`: the same in few words, where the
    /// question has any.
    fn loses(&mut self, losses: Option<String>, in_short: Option<String>) {
        let Some(open) = &mut self.open else {
            return;
        };
        open.losses_in_short = in_short;
        if open.shown.is_none() || losses.is_none() {
            open.losses = losses;
        } else if losses != open.losses {
            open.losses = losses;
            open.by = By::Itself;
            open.shown = None;
        }
    }

    /// For what draws the question: it is on the screen, with what to press for an answer.
    pub(super) fn is_shown(&mut self) {
        self.in_frame = true;
    }

    /// A frame was drawn. A question that is not in it is over: whoever presses there again
    /// presses for the first time, as far as they can tell. Returns whether it is over unseen:
    /// no frame has had room for what it says.
    #[must_use]
    pub(super) fn frame_done(&mut self) -> bool {
        if !std::mem::take(&mut self.in_frame) {
            return self.open.take().is_some_and(|open| open.shown.is_none());
        }
        if let Some(open) = &mut self.open {
            open.shown.get_or_insert_with(Instant::now);
        }
        false
    }

    /// Whether the window that is open came with a question, just now: a press there was still
    /// meant for what opened it.
    pub(super) fn opened_the_window(&self) -> bool {
        let just = |open: &Question| open.by == By::Outside && !open.has_rested();
        self.open.as_ref().is_some_and(just)
    }

    /// The question is over where another window is open than it was asked in, another page of
    /// it, or something else is typed there; and where what it is about does not `stand` there
    /// any more.
    fn check(&mut self, here: Option<Here>, stands: bool) {
        self.open = (self.open.take()).filter(|open| Some(open.here) == here && stands);
    }
}

impl App {
    /// What the open window asks to be pressed again.
    pub(crate) fn question(&self) -> Option<&About> {
        self.asking.about()
    }

    pub(super) fn here(&self) -> Option<Here> {
        let mut number = DefaultHasher::new();
        match &self.modal {
            // ("Decline" is another question than "Leave", or "Withdraw request", and so is
            // leaving older versions, too: the details may say so only after it was asked.)
            Some(Modal::RoomInfo(info)) => {
                let older = info.details.as_ref().is_some_and(|it| it.older_rooms);
                (info.typed(), info.invited(), info.knocked(), older).hash(&mut number);
            }
            Some(Modal::Keywords(popup)) => popup.input.as_str().hash(&mut number),
            // (Once no chat is being made any more, it is typed there for another try.)
            Some(Modal::New(popup)) => {
                (popup.message.as_str(), popup.takes_message()).hash(&mut number);
            }
            _ => {}
        }
        Some(Here {
            window: self.window_open()?,
            typed: number.finish(),
        })
    }

    /// `about`, which asks first, was pressed in the open window, where it is highlighted.
    #[must_use]
    pub(super) fn pressed(&mut self, about: About) -> Pressed {
        self.check_question();
        let Some(here) = self.here() else {
            return Pressed::Waits;
        };
        debug_assert!(about.stands_in(self), "what was pressed is not highlighted");
        self.asking.press(about, here)
    }

    /// The highlighted row of Room info or user info was pressed for something that asks
    /// first. Whether that was the answer.
    #[must_use]
    pub(super) fn row_pressed(&mut self, question: Confirm) -> bool {
        self.clear_subprompts();
        match self.pressed(About::Row(question)) {
            Pressed::Yes => true,
            Pressed::Asks => {
                self.show_question();
                false
            }
            Pressed::Waits => false,
        }
    }

    /// The highlighted row of Room info or user info asks, and it was not pressed there.
    pub(super) fn row_asks(&mut self, question: Confirm, by: By) {
        self.clear_subprompts();
        if let Some(here) = self.here() {
            self.asking.ask(About::Row(question), here, by);
            self.show_question();
        }
    }

    /// What the highlighted row of Room info or user info asks.
    pub(super) fn row_question(&self) -> Option<&Confirm> {
        let Some(About::Row(question)) = self.question() else {
            return None;
        };
        Some(question)
    }

    /// A direct chat has come to the list of rooms, or a room has become one. Whether to start
    /// a chat is asked about somebody there is none with, and this one may be with them (whom
    /// it is with is not known here): the next press looks for it first.
    pub(super) fn direct_chat_came(&mut self) {
        if matches!(self.row_question(), Some(Confirm::NewChat(_))) {
            self.asking.withdraw();
        }
    }

    /// After the user's `input`. "New chat" and the login ask beside a field, about what would be
    /// gone for good: the message that is written there, or the session that its password opens
    /// again. Whatever else is done there than what asks takes the question back, be it typing, a
    /// paste, or a tap on the field that has the focus already.
    pub(super) fn question_used(&mut self, input: Input) {
        let stays = std::mem::take(&mut self.asking.stays);
        let beside_a_field = matches!(self.question(), Some(About::Message | About::LogoutAtLogin));
        if beside_a_field && input != Input::Other && !stays {
            self.asking.withdraw();
            // (A tap on the page's field changes nothing else that a frame would show.)
            self.dirty = true;
        }
    }

    /// What was pressed cannot be done: the window says why, and asks nothing any more. What was
    /// chosen or typed there about somebody closes, as it does where something begins.
    pub(super) fn refuse(&mut self, why: impl Into<String>) {
        self.clear_subprompts();
        self.refuse_what_is_open(why);
    }

    /// What was chosen or typed cannot be done: the window says why, and that stays to be tried
    /// again.
    pub(super) fn refuse_what_is_open(&mut self, why: impl Into<String>) {
        let why = self.or_unreached(why);
        self.asking.withdraw();
        let error = match &mut self.modal {
            Some(Modal::RoomInfo(info)) => &mut info.error,
            Some(Modal::UserInfo(popup)) => &mut popup.error,
            Some(Modal::Keywords(popup)) => &mut popup.error,
            Some(Modal::Login(form)) => return form.set_attempt_error(why),
            _ => return,
        };
        *error = Some(why);
    }

    /// A question stands alone: what was open at the row to be chosen or typed closes.
    pub(super) fn clear_subprompts(&mut self) {
        match &mut self.modal {
            Some(Modal::RoomInfo(info)) => info.clear_subprompts(),
            Some(Modal::UserInfo(popup)) => popup.clear_subprompts(),
            _ => {}
        }
    }

    fn show_question(&mut self) {
        match &mut self.modal {
            Some(Modal::RoomInfo(info)) => info.show_question(),
            Some(Modal::UserInfo(popup)) => popup.show_question(),
            _ => {}
        }
    }

    /// Esc where a row, an address or a keyword asks: that is taken back, and nothing else.
    /// (The list of roles closes with what it asks.)
    pub(super) fn escapes_question(&mut self) -> bool {
        let asks = matches!(
            self.question(),
            Some(About::Row(_) | About::Address(_) | About::Keyword(_))
        );
        if asks {
            self.asking.withdraw();
        }
        asks
    }

    /// Drops the question where it does not belong to what is open now, and has it read again
    /// where it says something else. This runs before the question counts for anything (an
    /// input, a press, a frame), and after whatever may change a window or its list.
    pub(crate) fn check_question(&mut self) {
        let Some(about) = self.question() else {
            return;
        };
        let (here, stands) = (self.here(), about.stands_in(self));
        self.asking.check(here, stands);
        // (The words before a logout are not drawn with the question.)
        let (losses, in_short) = match self.question() {
            Some(About::Logout) => (self.logout_losses(), None),
            Some(About::LogoutAtLogin) => (self.losses_at_login(), None),
            Some(About::Row(Confirm::Leave)) => {
                (self.leaving_loses(), self.leaving_loses_in_short())
            }
            _ => return,
        };
        self.asking.loses(losses, in_short);
    }

    /// What the open question says is lost by a yes, where it says it in the middle of its words.
    pub(crate) fn question_loses(&self) -> Option<&str> {
        self.asking.open.as_ref()?.losses.as_deref()
    }

    /// The same in few words.
    pub(crate) fn question_loses_in_short(&self) -> Option<&str> {
        self.asking.open.as_ref()?.losses_in_short.as_deref()
    }

    /// For what draws the question: see [`Asking::is_shown`].
    pub(crate) fn question_is_shown(&mut self) {
        self.asking.is_shown();
    }

    /// A frame was drawn, with everything in it.
    pub(crate) fn question_frame_done(&mut self) {
        let asked = self.question().is_some();
        if self.asking.frame_done() {
            self.show_toast(NO_ROOM);
        }
        // While something is asked, a window tells nothing else: the frame that has no room for the
        // question lacks both.
        if asked && self.question().is_none() {
            self.dirty = true;
        }
    }

    /// For the tests: the user sees what the app shows now, before the next press.
    #[cfg(test)]
    pub(crate) fn is_seen(&mut self) {
        let size = match self.screen {
            screen if screen.is_empty() => (100, 30),
            screen => (screen.width, screen.height),
        };
        let backend = ratatui::backend::TestBackend::new(size.0, size.1);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, self)).unwrap();
    }
}

/// For the tests and the fuzzers: a question without the presses that lead to it.
#[cfg(any(test, feature = "fuzzing"))]
mod asked_for_tests {
    use super::About;
    use crate::app::App;
    use crate::manage::{InfoRow, SettingSubview, address_entries};
    use crate::modal::{Modal, Setting};

    impl App {
        /// What the open window asks. (It is an error to ask this where none is open: there a
        /// question has gone with its window.)
        pub(crate) fn window_asks(&self) -> Option<About> {
            assert!(self.modal.is_some(), "a window is open");
            self.question().cloned()
        }

        /// The open window asks this, where it stands, as if the user had pressed there once
        /// and seen it; or nothing any more, whatever asked it or answered.
        pub(crate) fn set_window_asks(&mut self, about: Option<About>) {
            let Some(about) = about else {
                return self.asking.withdraw();
            };
            self.highlight(&about);
            assert!(about.stands_in(self), "{about:?} is not highlighted");
            let here = self.here().expect("a window is open");
            self.asking.ask(about, here, super::By::Press);
            self.check_question();
            self.question_is_shown();
            self.question_frame_done();
        }

        /// The row or the entry that is asked about.
        fn highlight(&mut self, about: &About) {
            let ctx = match &self.modal {
                Some(Modal::UserInfo(popup)) => Some(self.user_info_ctx(&popup.user_id)),
                _ => None,
            };
            match (self.modal.as_mut().expect("a window is open"), about) {
                (Modal::Menu(menu), About::Entry(run)) => {
                    let at = menu.items.iter().position(|item| item.run == Some(*run));
                    menu.select(at.expect("it has that entry"));
                }
                (Modal::Settings(menu), About::Logout) => {
                    let at = Setting::ALL.iter().position(|it| *it == Setting::Logout);
                    menu.selected = at.expect("it has that setting");
                }
                (Modal::Keywords(popup), About::Keyword(word)) => {
                    let at = popup.keywords().iter().position(|known| known == word);
                    popup.select(at.expect("it has that keyword"));
                }
                (Modal::UserInfo(popup), About::Row(question)) => {
                    let ctx = ctx.expect("it has a context");
                    let rows = popup.rows(&ctx).len();
                    let stands = |at: &usize| {
                        popup.select(*at, &ctx);
                        popup.question_stands(question, &ctx)
                    };
                    (0..rows).find(stands).expect("it has a row for that");
                }
                (Modal::RoomInfo(info), About::Row(question)) => {
                    let rows = info.rows();
                    let mut stands = |row: &InfoRow| {
                        info.select(*row);
                        info.question_stands(question)
                    };
                    rows.iter()
                        .find(|row| stands(row))
                        .expect("it has a row for that");
                }
                (Modal::RoomInfo(info), About::Address(address)) => {
                    let entries = address_entries(info.details.as_ref().expect("its details"));
                    let Some(SettingSubview::Addresses { selected, .. }) = info.on_top.page_mut()
                    else {
                        panic!("no addresses are shown");
                    };
                    let at = entries.iter().position(|entry| entry.alias == *address);
                    *selected = at.expect("it has that address");
                }
                // No row, or one that is chosen in a list of its own.
                _ => {}
            }
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(Asking {
    open,
    in_frame,
    by_held_key,
    stays,
});

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Action;
    use crate::app::App;
    use crate::app::inventory::fixtures;
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    };
    use crate::matrix::{
        DevicesCmd, DevicesEvent, MatrixCmd, MatrixEvent, MatrixHandle, Queued, RoomMember,
    };
    use crate::menu::{Anchor, Item, Menu, Target};
    use crate::modal::SettingsMenu;
    use crate::model::ItemRef;
    use crate::people::{UserAction, UserInfoRow};
    use crate::person::{Own, Person};
    use crate::platform::Platform;
    use crate::time::given::GivenClock;
    use crate::ui::hit::HitId;

    /// The settings opened twice: two windows, however alike they are.
    fn windows() -> [Here; 2] {
        let mut app = App::demo();
        [(); 2].map(|()| {
            app.open_modal(Modal::Settings(settings(Setting::Logout)));
            app.here().unwrap()
        })
    }

    fn settings(at: Setting) -> SettingsMenu {
        SettingsMenu::select_on(at, false, Platform::Terminal)
    }

    /// A frame with the question in it, in full.
    fn shows(asking: &mut Asking) {
        asking.is_shown();
        assert!(!asking.frame_done());
    }

    fn row(user_id: &str) -> About {
        About::Row(Confirm::Remove(user_id.into()))
    }

    #[test]
    fn a_press_asks_and_the_next_one_is_the_answer() {
        let _clock = GivenClock::start();
        let [window, _] = windows();
        let mut asking = Asking::default();
        assert_eq!(asking.about(), None);
        assert_eq!(asking.press(About::Logout, window), Pressed::Asks);
        assert_eq!(asking.about(), Some(&About::Logout));
        shows(&mut asking);
        // No time has to pass: whoever pressed here knows what they are asked.
        assert_eq!(asking.press(About::Logout, window), Pressed::Yes);
        // It was answered once.
        assert_eq!(asking.about(), None);
        assert_eq!(asking.press(About::Logout, window), Pressed::Asks);
    }

    /// Two presses that come before anything is drawn, as from the queue of a slow terminal.
    #[test]
    fn nobody_answers_what_no_frame_has_shown() {
        let clock = GivenClock::start();
        let [window, _] = windows();
        let mut asking = Asking::default();
        assert_eq!(asking.press(About::Logout, window), Pressed::Asks);
        for _ in 0..3 {
            clock.pass(GUARD);
            assert_eq!(asking.press(About::Logout, window), Pressed::Waits);
            // It waits for its frame, whatever else happens meanwhile.
            asking.check(Some(window), true);
            assert_eq!(asking.about(), Some(&About::Logout));
        }
        shows(&mut asking);
        assert_eq!(asking.press(About::Logout, window), Pressed::Yes);
    }

    /// Its window became too small, or something else is drawn over it.
    #[test]
    fn a_question_that_a_frame_does_not_show_is_over() {
        let [window, _] = windows();
        for (shown_before, news, unseen) in [
            (false, false, true),
            (true, false, false),
            // It says something else since then.
            (true, true, true),
        ] {
            let mut asking = Asking::default();
            asking.ask(About::Logout, window, By::Press);
            if shown_before {
                shows(&mut asking);
            }
            if news {
                asking.loses(Some("your keys".into()), None);
            }
            assert_eq!(asking.frame_done(), unseen);
            assert!(!asking.frame_done(), "told once");
            assert_eq!(asking.about(), None);
            // There is room for it again: that does not bring it back.
            shows(&mut asking);
            assert_eq!(asking.press(About::Logout, window), Pressed::Asks);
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
            for repeat in 0..75 {
                match asking.press(About::Logout, window) {
                    Pressed::Asks => asked += 1,
                    Pressed::Waits => {}
                    Pressed::Yes => panic!("a held key answered"),
                }
                asking.by_held_key = true;
                if room {
                    asking.is_shown();
                }
                // (Nor is it told again and again that there is none.)
                assert_eq!(asking.frame_done(), !room && repeat == 0);
                clock.pass(REPEATS);
            }
            assert_eq!(asked, 1);
            // Let go of, and pressed again.
            asking.by_held_key = false;
            let then = if room { Pressed::Yes } else { Pressed::Asks };
            assert_eq!(asking.press(About::Logout, window), then);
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
                let pressed = asking.press(row("@bob:example.org"), window);
                assert_eq!(pressed, Pressed::Waits, "{by:?}");
                assert_eq!(asking.opened_the_window(), by == By::Outside);
                clock.pass(GUARD / 7);
                shows(&mut asking);
            }
            clock.pass(Duration::from_millis(1));
            assert!(!asking.opened_the_window());
            let pressed = asking.press(row("@bob:example.org"), window);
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
            let pressed = asking.press(About::Logout, window);
            assert_eq!(pressed, Pressed::Yes, "{first:?}");
        }
    }

    #[test]
    fn a_question_that_comes_to_say_more_has_to_be_read_again() {
        let clock = GivenClock::start();
        let [window, _] = windows();
        let mut asking = Asking::default();
        let losses = |losses: &str| Some(losses.to_owned());
        // (Nothing is asked.)
        asking.loses(losses("a store"), None);
        assert_eq!(asking.press(About::Logout, window), Pressed::Asks);
        // It has not been read yet, whatever it says.
        asking.loses(losses("a store"), None);
        asking.loses(losses("two stores"), None);
        shows(&mut asking);
        // Not where it says the same, or that nothing is lost any more.
        let rested = |asking: &Asking| asking.open.as_ref().unwrap().has_rested();
        asking.loses(losses("two stores"), None);
        asking.loses(None, None);
        assert!(rested(&asking));
        // Lost again after that, or something else: the screen said otherwise meanwhile.
        for news in ["two stores", "a store and messages"] {
            asking.loses(losses(news), None);
            assert_eq!(asking.press(About::Logout, window), Pressed::Waits);
            shows(&mut asking);
            assert_eq!(asking.press(About::Logout, window), Pressed::Waits);
            clock.pass(GUARD);
            assert!(rested(&asking), "{news}");
        }
        assert_eq!(asking.press(About::Logout, window), Pressed::Yes);
    }

    #[test]
    fn a_question_about_something_else_takes_the_place_of_the_open_one() {
        let [window, _] = windows();
        let mut asking = Asking::default();
        for user_id in ["@bob:example.org", "@carol:example.org"] {
            assert_eq!(asking.press(row(user_id), window), Pressed::Asks);
            assert_eq!(asking.about(), Some(&row(user_id)));
            shows(&mut asking);
        }
        let ignore = About::Row(Confirm::Ignore("@carol:example.org".into()));
        assert_eq!(asking.press(ignore, window), Pressed::Asks);
        asking.withdraw();
        assert_eq!(asking.about(), None);
    }

    #[test]
    fn a_question_is_over_with_its_window_and_with_what_it_is_about() {
        let [window, other] = windows();
        assert!(window != other);
        let typed = Here {
            typed: window.typed + 1,
            ..window
        };
        let gone = [
            (None, true),
            (Some(other), true),
            (Some(typed), true),
            (Some(window), false),
        ];
        for (open, stands) in gone {
            let mut asking = Asking::default();
            asking.ask(About::Logout, window, By::Press);
            shows(&mut asking);
            asking.check(Some(window), true);
            assert_eq!(asking.about(), Some(&About::Logout));
            asking.check(open, stands);
            assert_eq!(asking.about(), None);
        }
        // Also where nothing looked in between.
        let mut asking = Asking::default();
        asking.ask(About::Logout, window, By::Press);
        shows(&mut asking);
        assert_eq!(asking.press(About::Logout, other), Pressed::Asks);
    }

    /// Also a notice that opens by itself, the one that a click opens in full, and the gallery
    /// that comes back once nothing is over it.
    #[test]
    fn whatever_opens_a_window_opens_another_one() {
        type Opens = fn(&mut App);
        fn note(app: &mut App) {
            app.modal = None;
            app.tell_later.push_back("The invitation went out".into());
            app.on_tick();
        }
        fn details(app: &mut App) {
            app.modal = None;
            app.show_toast("Notifications: blocked by the browser, allow them there. ".repeat(3));
            on_screen(app, (41, 23));
            let at = app.hits.rect_of(HitId::ToastDetails).unwrap();
            app.on_event(InputEvent::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: at.x + 2,
                row: at.y,
                modifiers: KeyModifiers::NONE,
            }));
        }
        fn gallery(app: &mut App) {
            if let Some(Modal::Gallery(list)) = app.modal.take() {
                app.gallery_behind = Some(list);
                app.on_tick();
            } else {
                let list = fixtures().into_iter().find(|it| it.name == "gallery list");
                (list.unwrap().setup)(app);
            }
        }
        let ways: [(&str, Opens); 3] = [
            ("a note", note),
            ("details", details),
            ("the gallery", gallery),
        ];
        let mut same = ways.to_vec();
        same.retain(|(what, open)| {
            let mut app = App::demo();
            let [first, second] = [(); 2].map(|()| {
                app.clicks_apart();
                open(&mut app);
                let window = app.window_open();
                assert!(window.is_some(), "{what}");
                window
            });
            first == second
        });
        let same: Vec<_> = same.into_iter().map(|(what, _)| what).collect();
        assert!(same.is_empty(), "{same:?}");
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
        let mut app = App::demo();
        for (selected, stands) in [(0, false), (1, true)] {
            menu.selected = selected;
            app.modal = Some(Modal::Menu(menu.clone()));
            assert_eq!(About::Entry(delete).stands_in(&app), stands);
            assert!(!About::Logout.stands_in(&app));
        }
        for (at, stands) in [(Setting::Logout, true), (Setting::Theme, false)] {
            app.modal = Some(Modal::Settings(settings(at)));
            assert_eq!(About::Logout.stands_in(&app), stands);
            assert!(!About::Entry(delete).stands_in(&app));
        }
        // The role that is chosen, of whom it is to be chosen for, and who is the last admin.
        let member = RoomMember {
            user_id: "@alice:example.org".into(),
            power_level: 100,
            own: true,
            ..RoomMember::default()
        };
        let mut chooser = RoleChooser::new(
            &Person::from_member(&member, true),
            Own {
                creator: true,
                level: 100,
                admins: 1,
            },
        );
        assert!(chooser.select(1));
        let level = chooser.chosen().unwrap().0;
        let alice = "@alice:example.org";
        let bob = "@bob:example.org";
        for window in ["user info role chooser", "room info role chooser"] {
            let list = fixtures().into_iter().find(|it| it.name == window);
            (list.unwrap().setup)(&mut app);
            for (busy, admins, user_id, level, stands) in [
                (None, 1, alice, level, true),
                (None, 1, alice, level + 1, false),
                (None, 1, bob, level, false),
                (None, 2, alice, level, false),
                (Some("Saving…"), 1, alice, level, false),
            ] {
                let mut chooser = chooser.clone();
                chooser.own.admins = admins;
                match &mut app.modal {
                    Some(Modal::UserInfo(popup)) => {
                        popup.on_top = OnTop::Roles(chooser);
                        popup.busy = busy;
                    }
                    Some(Modal::RoomInfo(info)) => {
                        info.on_top = OnTop::Roles(chooser);
                        info.busy = busy;
                    }
                    _ => panic!("{window}"),
                }
                let user_id = user_id.to_owned();
                let about = About::LastAdmin { user_id, level };
                let what = format!("{window}: {busy:?}, {admins}, {level}");
                assert_eq!(about.stands_in(&app), stands, "{what}");
            }
        }
    }

    /// Each at its own row, of the one the window is about, and not while something is under way.
    #[test]
    fn a_question_in_user_info_is_about_its_row() {
        const BOB: &str = "@bob:example.org";
        type Asks = fn(String) -> Confirm;
        let mut app = App::demo();
        let list = fixtures()
            .into_iter()
            .find(|it| it.name == "user info idle");
        (list.unwrap().setup)(&mut app);
        let ctx = app.user_info_ctx(BOB);
        let to: [(UserAction, Asks); 4] = [
            (UserAction::DirectChat, Confirm::NewChat),
            (UserAction::IgnoreToggle, Confirm::Ignore),
            (UserAction::Kick, Confirm::Remove),
            (UserAction::Unban, Confirm::Unban),
        ];
        let mut seen = 0;
        for banned in [false, true] {
            let Some(Modal::UserInfo(popup)) = &mut app.modal else {
                panic!("user info");
            };
            popup.initial_member = Some(RoomMember {
                user_id: BOB.into(),
                banned,
                removable: !banned,
                unbannable: banned,
                ..RoomMember::default()
            });
            for at in 0..popup.rows(&ctx).len() {
                for busy in [None, Some("Saving…")] {
                    let Some(Modal::UserInfo(popup)) = &mut app.modal else {
                        panic!("user info");
                    };
                    popup.select(at, &ctx);
                    popup.busy = busy;
                    let row = popup.current(&ctx);
                    for (action, question) in to {
                        let its = row == Some(UserInfoRow::Action(action)) && busy.is_none();
                        seen += usize::from(its);
                        let about = |user_id: &str| About::Row(question(user_id.to_owned()));
                        assert_eq!(about(BOB).stands_in(&app), its, "{action:?}");
                        assert!(!about("@eve:example.org").stands_in(&app), "{action:?}");
                    }
                }
            }
        }
        // (Two rows are there in both.)
        assert_eq!(seen, 6);
    }

    /// The app as it is used: a menu with "Delete" and the settings at "Log out", each with
    /// the words of its question.
    fn asking_windows() -> [(&'static str, App, UnboundedReceiver<MatrixCmd>); 2] {
        let open = |setting: Option<Setting>| {
            let mut app = App::demo();
            let (handle, mut commands) = MatrixHandle::for_test();
            app.is_demo = false;
            app.matrix = Some(handle);
            app.user_id = Some("@alice:example.org".into());
            match setting {
                Some(setting) => app.open_modal(Modal::Settings(settings(setting))),
                None => {
                    app.on_event(InputEvent::Key(KeyEvent::new(
                        KeyCode::Up,
                        KeyModifiers::ALT,
                    )));
                    let own = app.messages().iter().rposition(|it| it.own).unwrap();
                    let id = ItemRef::Event("$own:example.org".into());
                    let room = app.active;
                    app.rooms[room].messages[own].item = Some(id);
                    app.timeline.selected = Some(own);
                    press(&mut app, KeyCode::Menu);
                    let menu = open_menu(&mut app);
                    let delete = |item: &Item| item.run == Some(Run::Do(Action::Delete));
                    let at = menu.items.iter().position(delete);
                    menu.select(at.unwrap_or_else(|| panic!("{:?}", menu.items)));
                }
            }
            // (The settings ask as they open whether something waits to be sent.)
            app.on_matrix(MatrixEvent::Queued {
                request: None,
                queued: Queued::Nothing,
                drafts: Vec::new(),
            });
            app.after_a_pause();
            app.is_seen();
            while commands.try_recv().is_ok() {}
            (app, commands)
        };
        let (menu, from_menu) = open(None);
        let (settings, from_settings) = open(Some(Setting::Logout));
        [
            ("Again to delete", menu, from_menu),
            ("Enter again logs out", settings, from_settings),
        ]
    }

    fn open_menu(app: &mut App) -> &mut Menu {
        match &mut app.modal {
            Some(Modal::Menu(menu)) => menu,
            other => panic!("no menu, but {other:?}"),
        }
    }

    fn press(app: &mut App, code: KeyCode) {
        app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    fn enter(app: &mut App) {
        press(app, KeyCode::Enter);
    }

    fn on_screen(app: &mut App, size: (u16, u16)) -> String {
        let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    /// What was asked for is done: the message is deleted, or the user is logged out.
    fn done(commands: &mut UnboundedReceiver<MatrixCmd>) -> bool {
        std::iter::from_fn(|| commands.try_recv().ok())
            .any(|sent| matches!(sent, MatrixCmd::Logout | MatrixCmd::Redact { .. }))
    }

    const SIZE: (u16, u16) = (100, 30);

    /// Two presses in one go, before the app comes to draw anything.
    #[test]
    fn two_presses_before_the_next_frame_only_ask() {
        for (words, mut app, mut commands) in asking_windows() {
            assert!(!on_screen(&mut app, SIZE).contains(words), "{words}");
            for _ in 0..3 {
                enter(&mut app);
                assert!(!done(&mut commands), "{words}");
            }
            assert!(on_screen(&mut app, SIZE).contains(words), "{words}");
            enter(&mut app);
            assert!(done(&mut commands), "{words}");
            assert!(app.question().is_none() && app.modal.is_none(), "{words}");
        }
    }

    /// However often it was pressed before that could be the answer.
    #[test]
    fn the_worker_is_asked_once_for_a_question() {
        let [_, (_, mut app, mut commands)] = asking_windows();
        for _ in 0..3 {
            enter(&mut app);
        }
        let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(
            matches!(
                sent.as_slice(),
                [
                    MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { .. }),
                    MatrixCmd::AskQueued { .. }
                ]
            ),
            "{sent:?}"
        );
    }

    /// Space asks and answers there as well as Enter.
    #[test]
    fn a_key_that_is_held_down_in_a_window_asks_once_and_never_answers() {
        let clock = GivenClock::start();
        for code in [KeyCode::Enter, KeyCode::Char(' ')] {
            for (words, mut app, mut commands) in asking_windows() {
                let what = format!("{words}: {code:?}");
                clock.pass(GUARD);
                press(&mut app, code);
                clock.pass(Duration::from_millis(500));
                let held = KeyEvent {
                    kind: KeyEventKind::Repeat,
                    ..KeyEvent::new(code, KeyModifiers::NONE)
                };
                for _ in 0..75 {
                    assert!(on_screen(&mut app, SIZE).contains(words), "{what}");
                    app.on_event(InputEvent::Key(held));
                    clock.pass(Duration::from_millis(40));
                }
                let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
                // (For a logout the worker is asked whether messages are caught meanwhile.)
                let asked = usize::from(matches!(app.modal, Some(Modal::Settings(_))));
                let catches = sent
                    .iter()
                    .filter(|sent| matches!(sent, MatrixCmd::Devices(_)));
                assert_eq!(catches.count(), asked, "{what}: {sent:?}");
                // (And whether something waits to be sent, now and then: that may change.)
                let devices_or_queue = |sent: &MatrixCmd| {
                    matches!(sent, MatrixCmd::Devices(_) | MatrixCmd::AskQueued { .. })
                };
                assert!(sent.iter().all(devices_or_queue), "{what}: {sent:?}");
                // Let go of, and pressed again.
                press(&mut app, code);
                assert!(done(&mut commands), "{what}");
            }
        }
    }

    #[test]
    fn a_logout_that_comes_to_lose_more_has_to_be_read_again() {
        let clock = GivenClock::start();
        let [_, (words, mut app, mut commands)] = asking_windows();
        enter(&mut app);
        assert!(on_screen(&mut app, SIZE).contains(words));
        clock.pass(GUARD);
        for (stores, says) in [(1, "deletes the store kept"), (2, "deletes the 2 stores")] {
            app.on_matrix(MatrixEvent::EarlierStores(stores));
            // Nobody has seen that yet, and then nobody has read it yet.
            enter(&mut app);
            let screen = on_screen(&mut app, SIZE);
            assert!(screen.contains(words) && screen.contains(says), "{screen}");
            enter(&mut app);
            clock.pass(GUARD / 2);
            enter(&mut app);
            on_screen(&mut app, SIZE);
            enter(&mut app);
            assert!(!done(&mut commands), "{says}");
        }
        clock.pass(GUARD / 2);
        enter(&mut app);
        assert!(done(&mut commands));
    }

    /// Another number is another sentence, also a lower one. Once all is out nothing is left to
    /// be read.
    #[test]
    fn a_logout_whose_number_of_messages_changes_has_to_be_read_again() {
        let clock = GivenClock::start();
        let [_, (words, mut app, mut commands)] = asking_windows();
        let request = None;
        let hears = |app: &mut App, queued| {
            app.on_matrix(MatrixEvent::Queued {
                request,
                queued,
                drafts: Vec::new(),
            });
            on_screen(app, SIZE)
        };
        hears(&mut app, Queued::Something(2));
        enter(&mut app);
        assert!(on_screen(&mut app, SIZE).contains(words));
        clock.pass(GUARD);
        for (n, says) in [(3, "3 messages are not"), (1, "1 message is not")] {
            let screen = hears(&mut app, Queued::Something(n));
            assert!(screen.contains(words) && screen.contains(says), "{screen}");
            enter(&mut app);
            assert!(!done(&mut commands), "{says}");
        }
        clock.pass(GUARD);
        hears(&mut app, Queued::Nothing);
        enter(&mut app);
        assert!(done(&mut commands));
    }

    /// The same with drafts. But one that is only being stored is the same one, and nobody has
    /// to read anything again for that.
    #[test]
    fn a_draft_that_is_stored_while_a_logout_asks_is_no_news() {
        let clock = GivenClock::start();
        for more in [false, true] {
            let [_, (words, mut app, mut commands)] = asking_windows();
            let open = (app.open_room_id().unwrap().to_owned(), None);
            let mut drafts = Vec::new();
            let hears = |app: &mut App, drafts: &[(String, Option<String>)]| {
                app.on_matrix(MatrixEvent::Queued {
                    request: None,
                    queued: Queued::Nothing,
                    drafts: drafts.to_vec(),
                });
                on_screen(app, SIZE)
            };
            app.composer.set_text("half a sentence");
            hears(&mut app, &drafts);
            enter(&mut app);
            let screen = on_screen(&mut app, SIZE);
            assert!(screen.contains(words) && screen.contains("1 draft is not"));
            clock.pass(GUARD);
            drafts.push(open);
            if more {
                drafts.push(("!another:x".to_owned(), None));
            }
            let screen = hears(&mut app, &drafts);
            assert_eq!(screen.contains("2 drafts are not"), more, "{screen}");
            enter(&mut app);
            assert_eq!(done(&mut commands), !more);
            clock.pass(GUARD);
            if more {
                enter(&mut app);
                assert!(done(&mut commands), "it was read");
            }
        }
    }

    #[test]
    fn a_logout_that_loses_less_or_nothing_new_is_answered_at_once() {
        let _clock = GivenClock::start();
        let [_, (words, mut app, mut commands)] = asking_windows();
        app.on_matrix(MatrixEvent::EarlierStores(2));
        enter(&mut app);
        assert!(on_screen(&mut app, SIZE).contains(words));
        let request = match commands.try_recv() {
            Ok(MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { request })) => request,
            other => panic!("{other:?}"),
        };
        // What comes from the worker is good news, or none.
        let caught = true;
        let answer = DevicesEvent::CatchesAfterLogout { request, caught };
        app.on_matrix(MatrixEvent::Devices(answer));
        app.on_matrix(MatrixEvent::EarlierStores(2));
        assert!(on_screen(&mut app, SIZE).contains("are caught"));
        app.on_matrix(MatrixEvent::EarlierStores(0));
        on_screen(&mut app, SIZE);
        enter(&mut app);
        assert!(done(&mut commands));
    }

    /// End on "Log out", the last row: somebody looks around, and answers nothing.
    #[test]
    fn a_list_key_takes_the_logout_back_also_where_the_list_ends() {
        for code in [KeyCode::End, KeyCode::PageDown] {
            let [_, (words, mut app, mut commands)] = asking_windows();
            enter(&mut app);
            assert!(on_screen(&mut app, SIZE).contains(words), "{code:?}");
            press(&mut app, code);
            let Some(Modal::Settings(menu)) = &app.modal else {
                panic!("{code:?}");
            };
            assert_eq!(menu.current(), Setting::Logout, "{code:?}");
            assert!(!on_screen(&mut app, SIZE).contains(words), "{code:?}");
            enter(&mut app);
            assert!(!done(&mut commands), "{code:?}");
        }
    }

    #[test]
    fn a_question_without_room_for_its_words_is_over() {
        // Too narrow for the words, and for anything.
        for size in [(18, 30), (6, 4)] {
            for (words, mut app, mut commands) in asking_windows() {
                enter(&mut app);
                assert!(on_screen(&mut app, SIZE).contains(words), "{words}");
                assert!(!on_screen(&mut app, size).contains("gain"), "{words}");
                assert!(app.question().is_none(), "{words}");
                // There is room again: whoever presses there now is asked.
                assert!(!on_screen(&mut app, SIZE).contains(words), "{words}");
                enter(&mut app);
                assert!(!done(&mut commands), "{words}");
                assert!(on_screen(&mut app, SIZE).contains(words), "{words}");
            }
        }
    }

    /// Whoever has read the question needs no word about it, but the window may tell something else
    /// now.
    #[test]
    fn a_frame_that_has_no_room_for_a_question_any_more_is_followed_by_another() {
        for (words, mut app, _commands) in asking_windows() {
            enter(&mut app);
            assert!(on_screen(&mut app, SIZE).contains(words), "{words}");
            app.toast = None;
            app.take_dirty();
            assert!(!on_screen(&mut app, (18, 30)).contains("gain"), "{words}");
            assert!(app.take_dirty(), "{words}");
            assert!(app.toast.is_none(), "{words}");
            on_screen(&mut app, (18, 30));
            assert!(!app.take_dirty(), "one is enough: {words}");
        }
    }

    /// Nothing else would tell why nothing comes of pressing there.
    #[test]
    fn a_window_that_has_no_room_to_ask_says_so() {
        for (words, mut app, mut commands) in asking_windows() {
            let small = (if words.contains("delete") { 18 } else { 60 }, 5);
            for _ in 0..2 {
                on_screen(&mut app, small);
                app.toast = None;
                app.take_dirty();
                enter(&mut app);
                assert!(app.take_dirty(), "{words}");
                assert!(!on_screen(&mut app, small).contains("gain"), "{words}");
                // The next frame is due, and has the notice.
                assert!(app.take_dirty(), "{words}");
                assert_eq!(app.toast.as_ref().unwrap().0, NO_ROOM);
                assert!(!done(&mut commands), "{words}");
            }
        }
    }

    #[test]
    fn a_question_is_over_once_something_else_is_highlighted() {
        let wheel = |lines| InputEvent::Scroll {
            column: 50,
            row: 15,
            lines,
        };
        let key = |code| InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));
        // There and back, with no frame in between.
        for (away, back) in [
            (key(KeyCode::Up), key(KeyCode::Down)),
            (wheel(-1), wheel(1)),
            (key(KeyCode::Home), key(KeyCode::End)),
        ] {
            for (words, mut app, mut commands) in asking_windows() {
                enter(&mut app);
                assert!(on_screen(&mut app, SIZE).contains(words), "{words}");
                app.on_event(away.clone());
                assert!(app.question().is_none(), "{words}: {away:?}");
                app.on_event(back.clone());
                assert!(
                    !on_screen(&mut app, SIZE).contains(words),
                    "{words}: {away:?}"
                );
                done(&mut commands);
            }
        }
        // By its first letter, too, in a menu.
        let [(words, mut app, _), _] = asking_windows();
        enter(&mut app);
        press(&mut app, KeyCode::Char('r'));
        assert!(app.question().is_none(), "{words}");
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
