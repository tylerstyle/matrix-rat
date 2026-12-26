//! An Enter that is held down answers no question that it opened itself.
//!
//! The Enter that runs `/ban`, or takes "Leave…" in the palette, is still down as the window
//! with the question opens, and what comes while it is down is for what was there before. The
//! browser and some terminals say of a key that it is held ([`KeyEventKind::Repeat`]). In the
//! others it looks as if it were pressed again and again: there an Enter counts as the same
//! one for a moment after the window opened ([`GUARD`]), and for as long as more of them come
//! as fast as a held key repeats itself. The second press of a double click on Enter is taken
//! for the same one, too.
//!
//! A question that is asked in the window itself, by its own row or button, is answered by the
//! next press at once: only where a key is said to be held does it wait to be let go of.
//! (What a tap asks from outside of the window has [`InfoPopup::just_asked`].) So it is with
//! the other keys that ask and answer: Del at a row, and the ones that ignore a member or take
//! a saved message off the list.

use std::mem::Discriminant;
use std::time::Duration;

use super::App;
use crate::action::Action;
use crate::input::{KeyCode, KeyEvent, KeyEventKind};
#[cfg(doc)]
use crate::manage::InfoPopup;
use crate::manage::{RoleChooser, SettingSubview, Stage};
use crate::modal::Modal;
use crate::saved::Stage as SavedStage;
use crate::time::Instant;
use crate::verify::GUARD;

/// A key that is held down comes again within this, once it has begun to repeat itself.
const APART: Duration = Duration::from_millis(250);

/// The window that is open: which kind (`None` for the help), which of those opened so far, and
/// which page of it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Window {
    kind: Option<Discriminant<Modal>>,
    opened: u64,
    stage: Option<Stage>,
    ban: bool,
}

/// Whether Enter would answer a question of this window, or send what it asks for before
/// something is done that others see.
fn asks(modal: &Modal) -> bool {
    let last_admin = |chooser: &Option<RoleChooser>| {
        chooser
            .as_ref()
            .is_some_and(|chooser| chooser.confirm_last_admin)
    };
    match modal {
        Modal::RoomInfo(info) => {
            info.confirm.is_some()
                || info.ban_prompt.is_some()
                || last_admin(&info.role_chooser)
                || matches!(
                    info.setting_view,
                    Some(SettingSubview::Addresses {
                        confirm_delete: Some(_),
                        ..
                    })
                )
        }
        Modal::UserInfo(user) => {
            user.confirm.is_some() || user.ban_prompt.is_some() || last_admin(&user.role_chooser)
        }
        Modal::New(form) => matches!(form.stage, Stage::Preview | Stage::Invite),
        Modal::Menu(menu) => menu.armed.is_some(),
        Modal::Settings(menu) => menu.confirm_logout,
        Modal::Keywords(popup) => popup.confirm.is_some(),
        Modal::Collect(popup) => popup.asks(),
        Modal::ReasonConfirm(_) | Modal::Report(_) => true,
        // With a guard of their own, or nothing that Enter would answer.
        Modal::Login(_)
        | Modal::Recovery(_)
        | Modal::Emoji(_)
        | Modal::QuickReact(_)
        | Modal::Verify(_)
        | Modal::Search(_)
        | Modal::Palette(_)
        | Modal::GlobalSearch(_)
        | Modal::OwnProfile(_)
        | Modal::Keybinds(_)
        | Modal::IgnoredUsers(_)
        | Modal::Pinned(_)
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
        | Modal::Saved(_)
        | Modal::Gallery(_)
        | Modal::Toast(_) => false,
    }
}

impl App {
    pub(super) fn window_open(&self) -> Option<Window> {
        let opened = self.modal_gen;
        let Some(modal) = &self.modal else {
            return self.help_open.then_some(Window {
                kind: None,
                opened,
                stage: None,
                ban: false,
            });
        };
        Some(Window {
            kind: Some(std::mem::discriminant(modal)),
            opened,
            stage: if let Modal::New(form) = modal {
                Some(form.stage)
            } else {
                None
            },
            ban: matches!(modal, Modal::UserInfo(user) if user.ban_prompt.is_some())
                || matches!(modal, Modal::RoomInfo(info) if info.ban_prompt.is_some()),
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
        let now = Instant::now();
        // Another press, or nothing was opened by the one that is held.
        self.enter_opened = self.enter_opened.filter(|until| held || now < *until);
        if let Some(until) = &mut self.enter_opened {
            *until = (*until).max(now + APART);
        }
        let opened = self.enter_opened.is_some();
        match &self.modal {
            Some(modal) => (held && opened) || ((held || opened) && asks(modal)),
            // Enter closes the help.
            None => self.help_open && (held || opened),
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
