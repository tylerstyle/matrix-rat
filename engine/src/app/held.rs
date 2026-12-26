//! An Enter that is held down answers no question that it opened itself, and does nothing else
//! in a window it opened.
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
//! A question that is asked in the window itself, by its own row or button, is answered by the
//! next press at once after that moment: only where a key is said to be held does it wait to be
//! let go of. (What a tap asks from outside of the window has [`InfoPopup::just_asked`].) So it
//! is with the other keys that ask and answer: Del at a row, and the ones that ignore a member
//! or take a saved message off the list.

use std::mem::Discriminant;
use std::time::Duration;

use super::App;
use crate::action::Action;
use crate::devices::{KeysStage, SessionStage};
use crate::input::{KeyCode, KeyEvent, KeyEventKind};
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

/// The window that is open: which kind (`None` for the help), which of those opened so far, and
/// which page of it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Window {
    kind: Option<Discriminant<Modal>>,
    opened: u64,
    stage: Option<Stage>,
    ban: bool,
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
/// its window ask from then on.)
fn enter_in(modal: &Modal) -> Enter {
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
        | Modal::Gallery(_)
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
                            | SettingSubview::UpgradeConfirm { .. }
                    )
                )
        }
        Modal::UserInfo(user) => {
            user.confirm.is_some() || user.ban_prompt.is_some() || last_admin(&user.role_chooser)
        }
        // (Of what it runs at once only "Try sending again" and "Cancel upload" can come first,
        // in the menu of a message that did not go out: that is what it was opened for.)
        Modal::Menu(menu) => menu.armed.is_some(),
        Modal::Settings(menu) => menu.confirm_logout,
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
        Modal::OwnProfile(_) | Modal::Saved(_) | Modal::PollForm(_) => false,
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

impl App {
    pub(super) fn window_open(&self) -> Option<Window> {
        let kind = self.modal.as_ref().map(std::mem::discriminant);
        if kind.is_none() && !self.help_open {
            return None;
        }
        Some(Window {
            kind,
            opened: self.modal_gen,
            stage: if let Some(Modal::New(form)) = &self.modal {
                Some(form.stage)
            } else {
                None
            },
            ban: matches!(&self.modal, Some(Modal::UserInfo(user)) if user.ban_prompt.is_some())
                || matches!(&self.modal, Some(Modal::RoomInfo(info)) if info.ban_prompt.is_some()),
        })
    }

    /// Whether `key` goes nowhere: an Enter that is still the one that opened the window, or a
    /// key that is held and has just asked the question it would answer.
    pub(super) fn is_held(&mut self, key: KeyEvent) -> bool {
        let held = key.kind == KeyEventKind::Repeat;
        if key.code != KeyCode::Enter {
            self.enter_let_go();
            return held && self.key_answers(key);
        }
        // Else it is another press, or nothing was opened by the one that is held.
        self.enter_opened = self.enter_opened.and_then(|until| same_press(until, held));
        let opened = self.enter_opened.is_some();
        let enter = match &self.modal {
            Some(modal) => enter_in(modal),
            // Enter closes the help.
            None if self.help_open => Enter::Acts,
            None => return false,
        };
        match enter {
            Enter::Shows => held && opened,
            Enter::Acts => held || (opened && !self.platform.tells_held_keys()),
            Enter::Settles => held || opened,
        }
    }

    /// Whether something is asked that `key`, which is not Enter, would answer: the key that
    /// asked does. (One that is typed has taken the question away as it was pressed.)
    fn key_answers(&self, key: KeyEvent) -> bool {
        let delete = key.code == KeyCode::Delete;
        if !delete && !matches!(key.code, KeyCode::Char(_)) {
            return false;
        }
        match &self.modal {
            Some(Modal::RoomInfo(info)) => {
                info.confirm.is_some()
                    || matches!(
                        info.setting_view,
                        Some(SettingSubview::Addresses {
                            confirm_delete: Some(_),
                            ..
                        })
                    )
            }
            Some(Modal::Keywords(popup)) => popup.confirm.is_some(),
            Some(Modal::Saved(popup)) => {
                delete
                    && matches!(popup.stage, SavedStage::List)
                    && self.bookmarks.confirm.is_some()
            }
            Some(_) => false,
            None => {
                self.bookmarks.confirm.is_some()
                    && self.keymap.lookup(self.focus_context(), key) == Some(Action::SaveForLater)
            }
        }
    }

    /// Something else was done than pressing Enter: the next one is another press.
    pub(super) fn enter_let_go(&mut self) {
        self.enter_opened = None;
    }

    /// Enter was done with, `before` was the window until then: whether it opened another.
    pub(super) fn note_enter(&mut self, before: Option<Window>) {
        let now = self.window_open();
        if now != before {
            self.enter_opened = now.map(|_| Instant::now() + GUARD);
        }
    }
}
