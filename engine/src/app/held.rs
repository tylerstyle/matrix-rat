//! An Enter that is held down answers no question that it opened itself, does nothing else in a
//! window it opened, and sends no draft after it did something else.
//!
//! The Enter that runs `/ban`, or takes "Leave…" in the palette, is still down as the window
//! with the question opens, and what comes while it is down is for what was there before. The
//! browser says of a key that it is held ([`KeyEventKind::Repeat`]), and so another press is
//! known to be one there ([`Platform::tells_held_keys`]). In a terminal a held key looks as if
//! it were pressed again and again: there an Enter counts as the same one for a moment after
//! the window opened ([`GUARD`]), and for as long as more of them come as fast as a held key
//! repeats itself.
//!
//! What another press does within that moment is up to the window ([`Enter`]). Who presses
//! Enter at a message and again at the first entry of its menu means both, and has both where
//! they can be told from a held key. A question that nobody can have read yet is answered by
//! neither, everywhere, and nothing that others see is sent by it: the second press of a double
//! click on Enter would do it.
//!
//! A page that takes the place of another in the same window is a window here ([`Page`]), as is
//! the question that a page of its own asks.
//!
//! A question that is asked at a row or button, which asks to be pressed again, is answered by
//! the next press at once after that moment: only where a key is said to be held does it wait to
//! be let go of. (What a click asks has [`super::twice`], and [`InfoPopup::just_asked`] what one
//! asks from outside of the window.) So it is with the other keys that ask and answer: Del at a
//! row, and the ones that ignore a member or take a saved message off the list.
//!
//! The Enter that takes "Reply" in a menu, a room in the list or an entry of the palette is still
//! down as the message box has the focus again, maybe with a draft in it, which others would get
//! unfinished ([`App::is_still_down`]).

use std::mem::{Discriminant, discriminant};
use std::time::Duration;

use super::App;
use crate::action::{Action, Pane};
use crate::devices::{KeysStage, SessionStage};
use crate::input::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::keymap::EditorStage;
#[cfg(doc)]
use crate::manage::InfoPopup;
use crate::manage::{RoleChooser, SettingSubview, Stage};
use crate::modal::Modal;
#[cfg(doc)]
use crate::platform::Platform;
use crate::saved::Stage as SavedStage;
use crate::time::Instant;
use crate::verify::GUARD;

/// A key that is held down comes again within this, once it has begun to repeat itself.
const APART: Duration = Duration::from_millis(250);

/// Until when a key that comes again is still the press that counts `until` then: for good
/// while it is said to be `held`, else for as long as it comes as fast as a held one does.
fn same_press(until: Instant, held: bool) -> Option<Instant> {
    let now = Instant::now();
    (held || now < until).then(|| until.max(now + APART))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Modal(Discriminant<Modal>),
    Help,
    /// The picture viewer.
    Viewer,
}

/// The window that is open: which kind, which of those opened so far, and which page of it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Window {
    kind: Kind,
    opened: u64,
    page: Option<Page>,
}

/// A page that takes the place of the window's first one, and what is asked there: to Enter
/// each is as good as a window of its own.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    New(Stage),
    Setting(Discriminant<SettingSubview>),
    Role,
    Ban,
    Sessions(Discriminant<SessionStage>),
    Keys(Discriminant<KeysStage>),
    Keybinds(Discriminant<EditorStage>),
    Saved(Discriminant<SavedStage>),
}

/// The page that the window shows, where it has more than one.
fn page_of(modal: &Modal) -> Option<Page> {
    match modal {
        Modal::New(form) => Some(Page::New(form.stage)),
        Modal::RoomInfo(info) => {
            let setting = || info.setting_view.as_ref().map(discriminant);
            let role = || info.role_chooser.is_some().then_some(Page::Role);
            let ban = info.ban_prompt.is_some().then_some(Page::Ban);
            ban.or_else(role).or_else(|| setting().map(Page::Setting))
        }
        Modal::UserInfo(user) => {
            let role = || user.role_chooser.is_some().then_some(Page::Role);
            user.ban_prompt.is_some().then_some(Page::Ban).or_else(role)
        }
        Modal::Sessions(popup) => Some(Page::Sessions(discriminant(&popup.stage))),
        Modal::Keys(popup) => Some(Page::Keys(discriminant(&popup.stage))),
        Modal::Keybinds(editor) => Some(Page::Keybinds(discriminant(&editor.stage))),
        Modal::Saved(popup) => Some(Page::Saved(discriminant(&popup.stage))),
        // One page, or what comes next there comes by itself, or has a guard of its own.
        Modal::Login(_)
        | Modal::Recovery(_)
        | Modal::Emoji(_)
        | Modal::QuickReact(_)
        | Modal::Settings(_)
        | Modal::Verify(_)
        | Modal::Search(_)
        | Modal::Palette(_)
        | Modal::GlobalSearch(_)
        | Modal::OwnProfile(_)
        | Modal::Menu(_)
        | Modal::IgnoredUsers(_)
        | Modal::Report(_)
        | Modal::Pinned(_)
        | Modal::ReasonConfirm(_)
        | Modal::PollForm(_)
        | Modal::PollVote(_)
        | Modal::Stickers(_)
        | Modal::Details(_)
        | Modal::Threads(_)
        | Modal::Keywords(_)
        | Modal::Identities(_)
        | Modal::Doctor(_)
        | Modal::CrashNote(_)
        | Modal::Collect(_)
        | Modal::Gallery(_)
        | Modal::Toast(_) => None,
    }
}

/// Where Enter goes: the window that is open, or else what has the focus.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Window(Window),
    Pane(Pane),
}

/// What Enter does in a window, which decides what one does that comes right after the window
/// opened.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Enter {
    /// It opens what is selected, or shows the next match or another page: no more comes of it
    /// than that something is shown.
    Shows,
    /// It runs, changes or closes something, for the user alone or as the first step of more:
    /// not while it is held, but another press counts where it is known to be one.
    Acts,
    /// It answers a question, takes away what has to be read, or at once sends what others see
    /// or takes something back: nobody has read or chosen that yet, and so another press does
    /// not count either.
    Settles,
}

/// What Enter does in this window as it is now. (A row that asks before it does something has
/// its window ask from then on: `asks`, for the windows whose question is the app's, see
/// [`super::question`].)
fn enter_in(modal: &Modal, asks: bool) -> Enter {
    let last_admin = |chooser: &Option<RoleChooser>| {
        chooser
            .as_ref()
            .is_some_and(|chooser| chooser.confirm_last_admin)
    };
    let settles = match modal {
        Modal::Search(_)
        | Modal::GlobalSearch(_)
        | Modal::Pinned(_)
        | Modal::Threads(_)
        | Modal::Details(_)
        | Modal::Doctor(_)
        | Modal::CrashNote(_) => return Enter::Shows,
        // Its rows act at once, but for those that ask.
        Modal::RoomInfo(info) => {
            info.confirm.is_some()
                || info.ban_prompt.is_some()
                || last_admin(&info.role_chooser)
                || matches!(
                    info.setting_view,
                    Some(
                        SettingSubview::Addresses {
                            confirm_delete: Some(_),
                            ..
                        } | SettingSubview::EncryptConfirm { .. }
                            | SettingSubview::ListConfirm { .. }
                            | SettingSubview::UpgradeConfirm { .. }
                    )
                )
        }
        Modal::UserInfo(user) => {
            user.confirm.is_some() || user.ban_prompt.is_some() || last_admin(&user.role_chooser)
        }
        // (Of what it runs at once only "Try sending again" and "Cancel upload" can come first,
        // in the menu of a message that did not go out: that is what it was opened for.)
        Modal::Menu(_) | Modal::Settings(_) => asks,
        Modal::Keywords(popup) => popup.confirm.is_some(),
        Modal::Login(form) => form.logout_offered,
        Modal::New(form) => matches!(form.stage, Stage::Preview | Stage::Invite),
        Modal::Collect(popup) => popup.asks(),
        Modal::Sessions(popup) => match popup.stage {
            SessionStage::SignOut(_) | SessionStage::Grant(_) => true,
            SessionStage::List | SessionStage::Rename(_) => false,
        },
        Modal::Keys(popup) => match popup.stage {
            KeysStage::SetUp(_) | KeysStage::Key(_) | KeysStage::Catch(_) => true,
            KeysStage::Status | KeysStage::Export(_) | KeysStage::Import(_) => false,
        },
        Modal::Keybinds(editor) => match editor.stage {
            EditorStage::Conflict { .. } => true,
            // (There it takes the next key for an action, Enter as well.)
            EditorStage::Browse | EditorStage::Capture => false,
        },
        // Picking a room: a message is forwarded there, or a room put into a space.
        Modal::Palette(palette) => palette.pick.is_some(),
        // Else it goes into the draft.
        Modal::Emoji(picker) => picker.react_to.is_some(),
        // (The gallery saves and opens files, too: what it asks before a large one is for
        // [`App::asks_for_it_again`].)
        Modal::Gallery(_) | Modal::OwnProfile(_) | Modal::Saved(_) | Modal::PollForm(_) => false,
        Modal::QuickReact(_)
        | Modal::Stickers(_)
        | Modal::PollVote(_)
        | Modal::IgnoredUsers(_) => true,
        Modal::ReasonConfirm(_)
        | Modal::Report(_)
        // These have a guard of their own, too, for what they ask by themselves.
        | Modal::Recovery(_)
        | Modal::Verify(_)
        | Modal::Identities(_)
        // Closed by it, and not to pass by unread.
        | Modal::Toast(_) => true,
    };
    if settles { Enter::Settles } else { Enter::Acts }
}

/// Something was asked that the same key answers, or another way to the same thing: whether to
/// quit all the same, or to save a large file.
pub(super) struct Asked {
    /// `None` until the key that asked is done with, and after a click.
    by: Option<(KeyCode, KeyModifiers)>,
    until: Instant,
}

impl Asked {
    /// For the tests: until when.
    #[cfg(test)]
    pub(super) fn until(&mut self) -> &mut Instant {
        &mut self.until
    }
}

impl App {
    pub(super) fn window_open(&self) -> Option<Window> {
        let kind = match &self.modal {
            Some(modal) => Kind::Modal(discriminant(modal)),
            None if self.help_open => Kind::Help,
            None if self.images.viewer_open() => Kind::Viewer,
            None => return None,
        };
        Some(Window {
            kind,
            opened: self.modal_gen,
            page: self.modal.as_ref().and_then(page_of),
        })
    }

    /// Whether the open window asks something, or at once sends what others see: nobody has
    /// read or chosen that yet as it opens.
    pub(super) fn enter_settles(&self) -> bool {
        let settles = |modal: &Modal| enter_in(modal, self.question().is_some()) == Enter::Settles;
        self.modal.as_ref().is_some_and(settles)
    }

    pub(super) fn enter_place(&self) -> Place {
        self.window_open()
            .map_or(Place::Pane(self.focus), Place::Window)
    }

    /// Whether `key` goes nowhere: it is still the press that asked something or that opened the
    /// window, or a key that is held and has just asked the question it would answer.
    pub(super) fn is_held(&mut self, key: KeyEvent) -> bool {
        let held = key.kind == KeyEventKind::Repeat;
        if self.still_asks(key, held) {
            return true;
        }
        if key.code != KeyCode::Enter {
            self.enter_let_go();
            return held && self.key_answers(key);
        }
        // Else it is another press, or nothing was opened by the one that is held.
        self.enter_moved = self.enter_moved.and_then(|until| same_press(until, held));
        let opened = self.enter_moved.is_some();
        let enter = match &self.modal {
            Some(modal) => enter_in(modal, self.question().is_some()),
            // It closes either, or plays the video that the viewer shows.
            None if self.help_open || self.images.viewer_open() => Enter::Acts,
            None => return held && self.key_answers(key),
        };
        match enter {
            Enter::Shows => held && opened,
            Enter::Acts => self.is_still_down(key),
            Enter::Settles => held || opened,
        }
    }

    /// Whether `key` is held, as far as that is known: it says so, or it is an Enter that comes
    /// as one would that opened or closed a window or moved the focus and is still down.
    ///
    /// Such a one does not send what stands in the message box: a key that is said to be held
    /// did something else as it was pressed, or it would have sent it then. (It also may have
    /// taken a name that was offered. Where that is not told, the next Enter does send: the name
    /// and the message, Enter and Enter, is how one writes, however quickly.)
    pub(super) fn is_still_down(&self, key: KeyEvent) -> bool {
        key.kind == KeyEventKind::Repeat
            || (self.enter_moved.is_some() && !self.platform.tells_held_keys())
    }

    /// Something was asked, and whoever does it once more means it. The key that asked is
    /// another press only as an Enter is that opened a window, wherever it was pressed: held
    /// down, it would quit, or save the file, right after it asked.
    pub(super) fn asks_for_it_again(&mut self) {
        self.asked = Some(Asked {
            by: None,
            until: Instant::now() + GUARD,
        });
        self.notice_asks_again();
    }

    /// `key` was done with: what it asked is asked by it.
    pub(super) fn note_asked(&mut self, key: KeyEvent) {
        if let Some(asked) = &mut self.asked {
            asked.by.get_or_insert((key.code, key.modifiers));
        }
    }

    /// Whether `key` is still the press that asked something.
    fn still_asks(&mut self, key: KeyEvent, held: bool) -> bool {
        let same = |asked: &Asked| asked.by == Some((key.code, key.modifiers));
        self.asked = self.asked.take().filter(same).and_then(|asked| {
            let until = same_press(asked.until, held)?;
            Some(Asked { until, ..asked })
        });
        self.asked.is_some()
    }

    /// Whether something is asked that `key` would answer: the key that asked does. (In a
    /// window it is no Enter. One that is typed has taken the question away as it was pressed.)
    fn key_answers(&self, key: KeyEvent) -> bool {
        let delete = key.code == KeyCode::Delete;
        let typed = matches!(key.code, KeyCode::Char(_));
        match &self.modal {
            Some(Modal::RoomInfo(info)) if delete || typed => {
                info.confirm.is_some()
                    || matches!(
                        info.setting_view,
                        // (0 is the field, where Del deletes on.)
                        Some(SettingSubview::Addresses {
                            confirm_delete: Some(_),
                            focus: 1..,
                            ..
                        })
                    )
            }
            Some(Modal::Keywords(popup)) if delete || typed => popup.confirm.is_some(),
            Some(Modal::Saved(popup)) if delete => {
                matches!(popup.stage, SavedStage::List) && self.bookmarks.confirm.is_some()
            }
            Some(_) => false,
            None => {
                self.bookmarks.confirm.is_some()
                    && self.keymap.lookup(self.focus_context(), key) == Some(Action::SaveForLater)
            }
        }
    }

    /// Something else was done than pressing a key again: the next one is another press.
    pub(super) fn enter_let_go(&mut self) {
        self.enter_moved = None;
        self.asked = None;
    }

    /// Enter was done with, which went to `before`: whether the next one would go elsewhere.
    pub(super) fn note_enter(&mut self, before: Place) {
        if self.enter_place() != before {
            self.enter_may_be_down();
        }
    }

    /// The last Enter did something else than what one does here now, and may still be down.
    /// Also where it went to somebody else: it ran the app in the shell, or its `fg`, or ended
    /// the editor. Or where what it did shows only now: the file of an `/upload` is attached
    /// once it was looked at.
    pub fn enter_may_be_down(&mut self) {
        self.enter_moved = Some(Instant::now() + GUARD);
    }
}
