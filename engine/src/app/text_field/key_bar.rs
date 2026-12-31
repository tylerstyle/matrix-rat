//! The row of keys above a phone's keyboard, which has no Esc, Tab, Ctrl or arrows of its own: whether
//! it is there, and what a tap and a long press on one of its keys do. It is drawn in
//! `ui/keybar.rs`; which keys it has is in `keybar.rs`.

use crate::app::App;
use crate::input::{InputEvent, KeyEventKind};

impl App {
    /// Enables or disables the engine-drawn phone key bar row (`☰ Esc Tab Ctrl Alt ↵ ← ↑ ↓ → Paste`).
    pub fn set_key_bar(&mut self, visible: bool) {
        if self.key_bar != visible {
            self.key_bar = visible;
            if !visible {
                self.key_bar_latch.clear_all();
            }
            self.dirty = true;
        }
    }

    /// Whether the engine-drawn phone key bar row is currently enabled.
    pub fn key_bar_visible(&self) -> bool {
        self.key_bar
    }

    /// Current `Ctrl`/`Alt` latch state of the engine-drawn key bar.
    pub fn key_bar_latch(&self) -> crate::keybar::ModifierLatch {
        self.key_bar_latch
    }

    /// Updates the `Ctrl`/`Alt` latch state of the engine-drawn key bar (e.g. after a
    /// keyboard or `beforeinput` event consumes a one-shot latch).
    pub fn set_key_bar_latch(&mut self, latch: crate::keybar::ModifierLatch) {
        if self.key_bar_latch != latch {
            self.key_bar_latch = latch;
            self.dirty = true;
        }
    }

    /// A tap on `key` of the key bar: the event it stands for, for [`Self::on_event`]. None
    /// for `Ctrl` and `Alt`, which wait for the next key, for any key just after the app
    /// took the text field away ([`Self::key_bar_rests`]), and for the second one of a double
    /// tap whose first one asked something ([`twice`](crate::app::twice)).
    pub fn press_bar_key(&mut self, key: crate::keybar::BarKey) -> Option<InputEvent> {
        if self.key_bar_rests() || self.is_second_tap(key) {
            return None;
        }
        self.dirty = true;
        let event = self.key_bar_latch.press_bar(key);
        self.note_bar_tap(key, matches!(event, Some(InputEvent::Key(_))));
        event
    }

    /// An arrow of the key bar is still held after [`Self::press_bar_key`]: the next of its steps,
    /// as a keyboard sends a key again that is held down. It does nothing in what the first one
    /// opened ([`once`](crate::app::once)). None for every other key: it is pressed once.
    pub fn repeat_bar_key(&mut self, key: crate::keybar::BarKey) -> Option<InputEvent> {
        if !key.is_arrow() {
            return None;
        }
        let Some(InputEvent::Key(mut step)) = self.press_bar_key(key) else {
            return None;
        };
        step.kind = KeyEventKind::Repeat;
        // `Ctrl` or `Alt` was tapped for the first step, and this one is without it: it is the
        // same key all the same.
        if let Some((code, modifiers)) = &mut self.moved_by
            && *code == step.code
        {
            *modifiers = step.modifiers;
        }
        Some(InputEvent::Key(step))
    }

    /// Handles a long-press (>= 450 ms) on `Ctrl` or `Alt` on the key bar: locks the
    /// modifier across keys and shows a reminder toast when entering the locked state.
    pub fn long_press_bar_key(&mut self, key: crate::keybar::BarKey) {
        use crate::keybar::BarKey;
        if !self.key_bar_rests() && self.key_bar_latch.long_press_bar(key) {
            let note = match key {
                BarKey::Ctrl => "Ctrl is locked: tap Ctrl to release",
                BarKey::Alt => "Alt is locked: tap Alt to release",
                BarKey::Paste
                | BarKey::Esc
                | BarKey::Tab
                | BarKey::Enter
                | BarKey::Left
                | BarKey::Up
                | BarKey::Down
                | BarKey::Right
                | BarKey::Palette
                | BarKey::Record => return,
            };
            self.show_toast(note);
            self.dirty = true;
        }
    }

    /// Returns the key-bar button at grid cell `(col, row)`, if any.
    pub fn key_bar_hit(&self, col: u16, row: u16) -> Option<crate::keybar::BarKey> {
        if let Some((_, crate::ui::hit::HitId::KeyBar(key))) = self.hits.at_rect(col, row) {
            Some(key)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests;
