//! The mouse and the keys while a menu is open, and the mouse for the row of emojis: choosing, going
//! to an entry by its first letter, and closing. (The arrows and the other keys that go through a
//! list are in `app/lists.rs`, for the menu as for every list.)
//!
//! A click beside a menu closes it and does nothing else. A right click beside it closes it too, and
//! opens the menu of what it hit. A right click while no menu is open comes here as well.

use crate::app::App;
use crate::input::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crate::menu::{Anchor, Target};
use crate::modal::Modal;
use crate::ui::hit::HitId;

impl App {
    /// The menu's and standalone Quick-React Pill's share of the mouse: right clicks open
    /// menus, and while either is open a click runs an entry / reaction or closes it.
    /// True if the event was dealt with.
    pub(in crate::app) fn menu_mouse(&mut self, mouse: &MouseEvent, hit: Option<HitId>) -> bool {
        let open = self.menu_open();
        let qr_open = self.quick_react_open();
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) if qr_open => {
                self.dirty = true;
                match hit {
                    Some(HitId::QuickReact(idx)) => self.pick_quick_react(idx),
                    Some(HitId::QuickReactMore) => self.morph_quick_react_to_picker(None),
                    Some(HitId::Overlay) => {}
                    _ => self.modal = None,
                }
                true
            }
            MouseEventKind::Down(MouseButton::Left) if open => {
                self.dirty = true;
                match hit {
                    Some(HitId::Menu(index)) => self.run_menu_at(index),
                    Some(HitId::QuickReact(idx)) => {
                        let picked = self.modal.take().and_then(|modal| {
                            if let Modal::Menu(menu) = modal {
                                let emoji = menu.quick_react.as_ref()?.get(idx).copied()?;
                                let Target::Message(target) = menu.target else {
                                    return None;
                                };
                                Some((target, emoji))
                            } else {
                                None
                            }
                        });
                        if let Some((target, emoji)) = picked {
                            self.react_with_quick_emoji(&target, emoji);
                        }
                    }
                    Some(HitId::QuickReactMore) => {
                        let target = self.modal.take().and_then(|modal| {
                            if let Modal::Menu(menu) = modal
                                && let Target::Message(target) = menu.target
                            {
                                Some(target)
                            } else {
                                None
                            }
                        });
                        if let Some(target) = target {
                            if let Some(index) = self.find_message(&target) {
                                self.open_emoji_picker_for_message(index, None);
                            } else {
                                self.show_toast("That message has changed or is gone");
                            }
                        }
                    }
                    // Its border.
                    Some(HitId::Overlay) => {}
                    // Anywhere else closes it, and does nothing more.
                    _ => self.modal = None,
                }
                true
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if open || qr_open {
                    self.modal = None;
                    self.dirty = true;
                    if matches!(
                        hit,
                        Some(
                            HitId::Menu(_)
                                | HitId::QuickReact(_)
                                | HitId::QuickReactMore
                                | HitId::Overlay
                        )
                    ) {
                        return true;
                    }
                } else if self.modal.is_some()
                    || self.help_open
                    || self.images.viewer_open()
                    || self.video_open()
                {
                    // Another popup has the screen.
                    return false;
                }
                // With mouse capture switched off, a click that was still on its way
                // is the terminal's.
                if !self.mouse {
                    return open || qr_open;
                }
                self.open_menu_at(hit, Anchor::at(mouse.column, mouse.row));
                true
            }
            // Wheel scrolling over an open menu is handled by `App::scroll_at` so native
            // wheel notches and browser `InputEvent::Scroll` share one path.
            _ => false,
        }
    }

    pub(in crate::app) fn on_menu_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let plain = !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let quick_slot = if let KeyCode::Char(d @ '1'..='7') = code
            && plain
        {
            let idx = (d as u8 - b'1') as usize;
            match &self.modal {
                Some(Modal::Menu(menu))
                    if menu.quick_react_shown
                        && menu
                            .quick_react
                            .as_ref()
                            .is_some_and(|slots| idx < slots.len()) =>
                {
                    Some(idx)
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(idx) = quick_slot {
            let picked = self.modal.take().and_then(|modal| {
                if let Modal::Menu(menu) = modal {
                    let emoji = menu.quick_react.as_ref()?.get(idx).copied()?;
                    let Target::Message(target) = menu.target else {
                        return None;
                    };
                    Some((target, emoji))
                } else {
                    None
                }
            });
            if let Some((target, emoji)) = picked {
                self.react_with_quick_emoji(&target, emoji);
            }
            return;
        }
        let Some(Modal::Menu(menu)) = &mut self.modal else {
            return;
        };
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            KeyCode::Left => self.modal = None,
            KeyCode::Enter | KeyCode::Char(' ') => {
                let selected = menu.selected;
                self.run_menu_at(selected);
            }
            KeyCode::Char(letter) if plain => menu.jump(letter),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
