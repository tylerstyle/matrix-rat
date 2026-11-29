//! On-screen key bar state and `Ctrl`/`Alt` modifier latch for touch/phone views.
//!
//! Drawn by the engine (`ui::keybar`) only when the shell turns it on (`App::set_key_bar`);
//! the terminal app and desktop browsers leave it off so their layout is byte-identical.
//!
//! `Ctrl` and `Alt` follow a three-state cycle:
//! - one tap latches the modifier for the next key (clears once delivered);
//! - a second tap locks it across keys;
//! - a third tap releases it.

use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, ShellCommand};

/// The keys of the grid key bar, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BarKey {
    Esc,
    Tab,
    Ctrl,
    Alt,
    Left,
    Up,
    Down,
    Right,
    Palette,
    Paste,
    Submit,
}

impl BarKey {
    /// The nine fixed keys shown on every view when the key bar is enabled; [`Self::Paste`]
    /// and [`Self::Submit`] are appended at the right when a text target is active.
    pub const FIXED: [Self; 9] = [
        Self::Esc,
        Self::Tab,
        Self::Ctrl,
        Self::Alt,
        Self::Left,
        Self::Up,
        Self::Down,
        Self::Right,
        Self::Palette,
    ];

    /// Display label for the fixed keys (empty for [`Self::Paste`] and [`Self::Submit`],
    /// whose labels are chosen by `ui::keybar` for the active target and width).
    pub const fn fixed_label(self) -> &'static str {
        match self {
            Self::Esc => "Esc",
            Self::Tab => "Tab",
            Self::Ctrl => "Ctrl",
            Self::Alt => "Alt",
            Self::Left => "←",
            Self::Up => "↑",
            Self::Down => "↓",
            Self::Right => "→",
            Self::Palette => "☰",
            Self::Paste | Self::Submit => "",
        }
    }
}

/// The state of one modifier key (`Ctrl` or `Alt`) on the key bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LatchState {
    #[default]
    Off,
    /// Armed for the next key only; clears back to [`LatchState::Off`] once consumed.
    Latched,
    /// Held across keys until tapped again.
    Locked,
}

impl LatchState {
    /// Advances the three-state cycle on a tap: `Off -> Latched -> Locked -> Off`.
    pub const fn tap(self) -> Self {
        match self {
            Self::Off => Self::Latched,
            Self::Latched => Self::Locked,
            Self::Locked => Self::Off,
        }
    }

    /// Whether this modifier applies to the next key.
    pub const fn is_active(self) -> bool {
        match self {
            Self::Off => false,
            Self::Latched | Self::Locked => true,
        }
    }

    /// Consumes a one-shot latch after a key is delivered; leaves [`LatchState::Locked`]
    /// intact.
    pub const fn consume(self) -> Self {
        match self {
            Self::Off | Self::Latched => Self::Off,
            Self::Locked => Self::Locked,
        }
    }

    /// Stable string state name (`"off"`, `"latched"`, `"locked"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Latched => "latched",
            Self::Locked => "locked",
        }
    }
}

/// Pure state machine for the key bar's `Ctrl` and `Alt` modifier latch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModifierLatch {
    pub ctrl: LatchState,
    pub alt: LatchState,
}

impl ModifierLatch {
    /// Active key-bar modifiers (`CONTROL`, `ALT`, both, or `NONE`).
    pub fn modifiers(&self) -> KeyModifiers {
        let mut mods = KeyModifiers::NONE;
        if self.ctrl.is_active() {
            mods |= KeyModifiers::CONTROL;
        }
        if self.alt.is_active() {
            mods |= KeyModifiers::ALT;
        }
        mods
    }

    /// Whether either `Ctrl` or `Alt` is currently latched or locked.
    pub const fn is_active(&self) -> bool {
        self.ctrl.is_active() || self.alt.is_active()
    }

    /// Clears one-shot latches (`Latched -> Off`) while keeping locked modifiers.
    /// Returns `true` if either modifier changed state.
    pub fn clear_latched(&mut self) -> bool {
        let next_ctrl = self.ctrl.consume();
        let next_alt = self.alt.consume();
        let changed = next_ctrl != self.ctrl || next_alt != self.alt;
        self.ctrl = next_ctrl;
        self.alt = next_alt;
        changed
    }

    /// Resets both modifiers to [`LatchState::Off`].
    pub fn clear_all(&mut self) {
        self.ctrl = LatchState::Off;
        self.alt = LatchState::Off;
    }

    /// Handles a tap on one of the key bar's keys.
    ///
    /// - `Ctrl` and `Alt` advance their latch/lock state and emit no input event.
    /// - `Palette` (`☰`) clears one-shot latches and emits `ShellCommand::Palette`.
    /// - `Submit` clears one-shot latches and emits `ShellCommand::Submit`.
    /// - Every other key (`Esc`, `Tab`, arrows) applies active bar modifiers, clears
    ///   one-shot latches, and emits `InputEvent::Key`.
    pub fn press_bar(&mut self, key: BarKey) -> Option<InputEvent> {
        let code = match key {
            BarKey::Ctrl => {
                self.ctrl = self.ctrl.tap();
                return None;
            }
            BarKey::Alt => {
                self.alt = self.alt.tap();
                return None;
            }
            BarKey::Palette => {
                self.clear_latched();
                return Some(InputEvent::Shell(ShellCommand::Palette));
            }
            BarKey::Paste => {
                self.clear_latched();
                return Some(InputEvent::Shell(ShellCommand::Paste));
            }
            BarKey::Submit => {
                self.clear_latched();
                return Some(InputEvent::Shell(ShellCommand::Submit));
            }
            BarKey::Esc => KeyCode::Esc,
            BarKey::Tab => KeyCode::Tab,
            BarKey::Left => KeyCode::Left,
            BarKey::Up => KeyCode::Up,
            BarKey::Down => KeyCode::Down,
            BarKey::Right => KeyCode::Right,
        };
        let mods = self.modifiers();
        self.clear_latched();
        Some(InputEvent::Key(KeyEvent::new(code, mods)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latch_cycles_and_consumes_latched_not_locked() {
        let mut latch = ModifierLatch::default();
        assert_eq!(latch.ctrl, LatchState::Off);
        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
        assert_eq!(latch.ctrl, LatchState::Latched);
        assert_eq!(
            latch.press_bar(BarKey::Left),
            Some(InputEvent::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::CONTROL
            )))
        );
        assert_eq!(latch.ctrl, LatchState::Off);

        // Double tap locks across keys; third tap releases.
        latch.press_bar(BarKey::Alt);
        latch.press_bar(BarKey::Alt);
        assert_eq!(latch.alt, LatchState::Locked);
        assert_eq!(
            latch.press_bar(BarKey::Right),
            Some(InputEvent::Key(KeyEvent::new(
                KeyCode::Right,
                KeyModifiers::ALT
            )))
        );
        assert_eq!(latch.alt, LatchState::Locked);
        assert_eq!(
            latch.press_bar(BarKey::Palette),
            Some(InputEvent::Shell(ShellCommand::Palette))
        );
        assert_eq!(latch.alt, LatchState::Locked);
        assert_eq!(
            latch.press_bar(BarKey::Submit),
            Some(InputEvent::Shell(ShellCommand::Submit))
        );
        assert_eq!(latch.alt, LatchState::Locked);
        latch.press_bar(BarKey::Alt);
        assert_eq!(latch.alt, LatchState::Off);
    }
}
