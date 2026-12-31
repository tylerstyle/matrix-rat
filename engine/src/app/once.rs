//! A key that is held down does once what it does, however long that is
//! ([`KeyEventKind::Repeat`]). Only what moves, scrolls, or writes and deletes text goes on: of
//! the actions those that [`Action::goes_on_while_held`] names ([`App::perform_by`]), and of the
//! keys that a window has for itself those that [`App::goes_on`] knows. So whatever is new is
//! done once, without anybody thinking of it.
//!
//! What a key opens or closes, or where it moves the focus, is for another press: a held `r`
//! that opened a field with a name in it is not typed there ([`App::note_moved`]).
//!
//! Enter has rules of its own (`held.rs`). A terminal that does not tell a held key
//! ([`Platform::tells_held_keys`]) presses it again and again, and so it does more there.

use super::held::Place;
use super::text_field::Target;
use super::*;
use crate::action::Action;
use crate::devices::KeysStage;
use crate::input::{KeyEvent, KeyEventKind};
use crate::keymap;
use crate::modal::SettingKind;
#[cfg(doc)]
use crate::platform::Platform;

/// Where keys go: the window that is open or the pane with the focus, whether a video is over
/// it, and the text that is typed into there.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Goes {
    pub(super) place: Place,
    video: bool,
    text: Option<Target>,
}

impl App {
    pub(super) fn keys_go(&self) -> Goes {
        Goes {
            place: self.enter_place(),
            video: self.video_open(),
            text: self.target_text().map(|(target, _)| target),
        }
    }

    /// Does what `key` is bound to.
    pub(super) fn perform_by(&mut self, key: KeyEvent, action: Action) {
        if key.kind != KeyEventKind::Repeat || action.goes_on_while_held() {
            self.perform(action);
        }
    }

    /// `key` was done with, which went to `before`: whether it goes elsewhere now.
    pub(super) fn note_moved(&mut self, key: KeyEvent, before: Goes) {
        if key.kind != KeyEventKind::Repeat {
            let now = self.keys_go();
            // From one field of a window to the next an arrow goes on. What writes does not.
            let writes = matches!(
                key.code,
                KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete
            );
            let moved = (now.place, now.video) != (before.place, before.video)
                || (writes && now.text != before.text);
            let by_enter = key.code == KeyCode::Enter;
            self.moved_by = (moved && !by_enter).then_some((key.code, key.modifiers));
        }
    }

    /// Whether `key`, which is held down, does anything more in what is open now.
    pub(super) fn goes_on(&self, key: KeyEvent) -> bool {
        // (The arrow that leads from the message box to the messages goes on through these.)
        if self.moved_by == Some((key.code, key.modifiers)) {
            let bound = self.bound_key(key);
            return self.enter_place() == Place::Pane(self.focus)
                && !self.video_open()
                && bound.is_some_and(Action::goes_on_while_held);
        }
        let (code, mods) = keymap::normalize(key);
        // (The key editor takes the next key that is pressed for an action.)
        if code == KeyCode::Esc || self.is_keybinds_capturing() {
            return false;
        }
        let Some(modal) = &self.modal else {
            return if self.help_open {
                !self.closes_again(key) && scrolls(code, mods)
            } else if self.video_open() {
                false
            } else if self.images.viewer_open() {
                media::viewer_step(code, mods).is_some() && self.viewer_action(key).is_none()
            } else {
                self.goes_on_in_a_pane(code, mods)
            };
        };
        if self.closes_again(key) {
            return false;
        }
        if self.list_move(key).is_some() {
            return true;
        }
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let field = self.target_text().map(|(_, text)| text);
        // While its field is empty, a window may have the key for a row or a button.
        let edits = field.is_some_and(|text| !text.is_empty());
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            // (`is_held` has kept the ones back that do not.)
            KeyCode::Enter
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End => true,
            // Along a row, or through the values of a setting. Else they switch something.
            KeyCode::Left | KeyCode::Right => match modal {
                Modal::Settings(menu) if menu.editing.is_none() => {
                    menu.current().kind() == SettingKind::Choice
                }
                Modal::Emoji(_) | Modal::QuickReact(_) => true,
                Modal::RoomInfo(info) if plain && lists::on_first_page(info) => {
                    edits && !info.row_has_arrows()
                }
                _ => edits,
            },
            // It is for the row, whatever stands in the field.
            KeyCode::Delete if deletes_a_row(modal) => false,
            KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete if counts_as_typed(modal) => {
                true
            }
            KeyCode::Char(_) if shows_a_text(modal) => scrolls(code, mods),
            KeyCode::Char(' ') if plain => edits,
            KeyCode::Char(_) if plain => field.is_some(),
            KeyCode::Char(_) => edits && Self::is_line_edit_chord(code, mods),
            KeyCode::Backspace | KeyCode::Delete => edits,
            _ => false,
        }
    }

    /// The same where no window is. What the key is bound to there has its own answer
    /// ([`Self::perform_by`]).
    fn goes_on_in_a_pane(&self, code: KeyCode, mods: KeyModifiers) -> bool {
        let writes = self.focus == Pane::Composer;
        match (code, mods) {
            // It empties the draft, also the one that comes back as an edit is given up.
            (KeyCode::Char('c'), KeyModifiers::CONTROL) => false,
            // With nothing left to delete it takes the last file off.
            (KeyCode::Backspace, _) => !(writes && self.composer.is_empty()),
            // It takes what is offered. What is offered after that nobody has chosen.
            (KeyCode::Tab | KeyCode::Enter, KeyModifiers::NONE) => {
                !(writes && self.complete.active.is_some())
            }
            _ => true,
        }
    }
}

/// Whether the window shows a text that the letters scroll, too. (Not a notice: a space or a
/// letter that was being typed closes or scrolls none.)
fn shows_a_text(modal: &Modal) -> bool {
    matches!(
        modal,
        Modal::Details(_)
            | Modal::Doctor(_)
            | Modal::CrashNote(_)
            | Modal::Collect(collect::Popup::CatchUp(_))
    )
}

fn scrolls(code: KeyCode, mods: KeyModifiers) -> bool {
    crate::scroll::Text::default().key(code, mods)
}

/// Whether Del takes the highlighted row away, and nothing in the window's field.
fn deletes_a_row(modal: &Modal) -> bool {
    matches!(modal, Modal::IgnoredUsers(_) | Modal::Keywords(_))
        || matches!(modal, Modal::RoomInfo(info) if lists::on_first_page(info))
}

/// Whether the window's buttons wait until nothing is typed any more that was meant for what
/// was there before: a letter does nothing else there.
fn counts_as_typed(modal: &Modal) -> bool {
    matches!(modal, Modal::Verify(_))
        || matches!(modal, Modal::Keys(popup) if matches!(popup.stage, KeysStage::SetUp(_)))
}

#[cfg(test)]
mod steps;
#[cfg(test)]
mod tests;
