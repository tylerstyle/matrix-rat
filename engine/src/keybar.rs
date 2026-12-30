//! On-screen key bar state and `Ctrl`/`Alt` modifier latch for touch/phone views.
//!
//! Drawn by the engine (`ui::keybar`) only when the shell turns it on (`App::set_key_bar`);
//! the terminal app and desktop browsers leave it off so their layout is byte-identical.
//!
//! `Ctrl` and `Alt` follow Termux-style latch/lock rules:
//! - a tap toggles `Off <-> Latched` (armed for the next key only; clears once delivered);
//! - a long-press (>= 450 ms) locks the modifier across keys;
//! - a tap on a locked key releases it back to `Off`.

use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, ShellCommand};

/// The keys of the grid key bar: `Esc Tab Ctrl Alt`, `↵` (Enter), the four arrow keys,
/// `☰`, and `Paste` when a text target is active (`ui::keybar` draws `☰` at the far left
/// and `Paste` flush right).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BarKey {
    Paste,
    Esc,
    Tab,
    Ctrl,
    Alt,
    /// Enter (`↵`): what the arrows reach, this acts on, as on a keyboard. Without `Ctrl`
    /// or `Alt` it is [`ShellCommand::Enter`], so that in the message box it can do what
    /// the phone keyboard's Enter does there.
    Enter,
    Left,
    Up,
    Down,
    Right,
    Palette,
    /// Opt-in browser voice record/stop chip (`Rec` / ` ■ `), shown only when the
    /// `"Record voice messages"` setting is enabled (or a recording is active).
    Record,
}

impl BarKey {
    /// The ten fixed keys shown on every view when the key bar is enabled; [`Self::Paste`]
    /// joins them when a text target is active.
    pub const FIXED: [Self; 10] = [
        Self::Esc,
        Self::Tab,
        Self::Ctrl,
        Self::Alt,
        Self::Enter,
        Self::Left,
        Self::Up,
        Self::Down,
        Self::Right,
        Self::Palette,
    ];

    /// The four that go on while they are held.
    pub const fn is_arrow(self) -> bool {
        matches!(self, Self::Left | Self::Up | Self::Down | Self::Right)
    }

    /// Display label for the fixed keys (empty for [`Self::Paste`], whose label is chosen
    /// by `ui::keybar` for the available width).
    pub const fn fixed_label(self) -> &'static str {
        match self {
            Self::Esc => "Esc",
            Self::Tab => "Tab",
            Self::Ctrl => "Ctrl",
            Self::Alt => "Alt",
            // U+21B5 from the Arrows block, like `← ↑ ↓ →` (iOS draws that block in line;
            // Misc Technical glyphs such as `⏎` sit off the baseline there).
            Self::Enter => "↵",
            Self::Left => "←",
            Self::Up => "↑",
            Self::Down => "↓",
            Self::Right => "→",
            Self::Palette => "☰",
            Self::Paste | Self::Record => "",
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
    /// Toggles on a short tap: `Off -> Latched`, `Latched -> Off`, `Locked -> Off`.
    pub const fn tap(self) -> Self {
        match self {
            Self::Off => Self::Latched,
            Self::Latched | Self::Locked => Self::Off,
        }
    }

    /// Locks the modifier across keys on a long-press (>= 450 ms).
    pub const fn lock(self) -> Self {
        Self::Locked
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

    /// Handles a long-press (>= 450 ms) on `Ctrl` or `Alt`, locking that modifier across
    /// keys. Returns `true` when the modifier transitioned into [`LatchState::Locked`].
    pub fn long_press_bar(&mut self, key: BarKey) -> bool {
        match key {
            BarKey::Ctrl => {
                let newly_locked = self.ctrl != LatchState::Locked;
                self.ctrl = self.ctrl.lock();
                newly_locked
            }
            BarKey::Alt => {
                let newly_locked = self.alt != LatchState::Locked;
                self.alt = self.alt.lock();
                newly_locked
            }
            BarKey::Paste
            | BarKey::Esc
            | BarKey::Tab
            | BarKey::Enter
            | BarKey::Left
            | BarKey::Up
            | BarKey::Down
            | BarKey::Right
            | BarKey::Palette
            | BarKey::Record => false,
        }
    }

    /// Handles a tap on one of the key bar's keys.
    ///
    /// - `Ctrl` and `Alt` advance their latch/lock state and emit no input event.
    /// - `Palette` (`☰`) clears one-shot latches and emits `ShellCommand::Palette`.
    /// - `Paste` clears one-shot latches and emits `ShellCommand::Paste`.
    /// - `↵` with no modifier on emits `ShellCommand::Enter`: Enter, except in the message
    ///   box, where the app gives it what the phone keyboard's Enter does.
    /// - Every other key (`Esc`, `Tab`, `↵` with a modifier, arrows) applies active bar
    ///   modifiers, clears one-shot latches, and emits `InputEvent::Key` (so `Alt` then `↵`
    ///   is `Alt-Enter`, a line break in the composer).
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
            BarKey::Record => {
                self.clear_latched();
                return Some(InputEvent::Shell(ShellCommand::RecordVoice));
            }
            BarKey::Paste => {
                self.clear_latched();
                return Some(InputEvent::Shell(ShellCommand::Paste));
            }
            BarKey::Esc => KeyCode::Esc,
            BarKey::Tab => KeyCode::Tab,
            BarKey::Enter if !self.is_active() => {
                return Some(InputEvent::Shell(ShellCommand::Enter));
            }
            BarKey::Enter => KeyCode::Enter,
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
    fn tap_toggles_latched_and_long_press_locks_until_tapped_off() {
        let mut latch = ModifierLatch::default();
        assert_eq!(latch.ctrl, LatchState::Off);
        // Tap toggles Off <-> Latched (never accidentally locks).
        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
        assert_eq!(latch.ctrl, LatchState::Latched);
        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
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

        // Long-press locks across keys (returning true once on entry); tap releases.
        assert!(latch.long_press_bar(BarKey::Alt));
        assert_eq!(latch.alt, LatchState::Locked);
        assert!(!latch.long_press_bar(BarKey::Alt));
        assert_eq!(latch.alt, LatchState::Locked);
        assert!(!latch.long_press_bar(BarKey::Esc));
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
            latch.press_bar(BarKey::Paste),
            Some(InputEvent::Shell(ShellCommand::Paste))
        );
        assert_eq!(latch.alt, LatchState::Locked);
        latch.press_bar(BarKey::Alt);
        assert_eq!(latch.alt, LatchState::Off);

        // Long-press from Latched also transitions cleanly to Locked.
        latch.press_bar(BarKey::Ctrl);
        assert_eq!(latch.ctrl, LatchState::Latched);
        assert!(latch.long_press_bar(BarKey::Ctrl));
        assert_eq!(latch.ctrl, LatchState::Locked);
        latch.press_bar(BarKey::Ctrl);
        assert_eq!(latch.ctrl, LatchState::Off);
    }

    #[test]
    fn enter_alone_is_its_own_command_and_takes_the_latched_modifier() {
        let mut latch = ModifierLatch::default();
        // ↵ alone is not a plain Enter key: the app tells it from a keyboard's Enter (in
        // the message box it follows "Enter on phones").
        assert_eq!(
            latch.press_bar(BarKey::Enter),
            Some(InputEvent::Shell(ShellCommand::Enter))
        );
        assert_eq!(latch, ModifierLatch::default());
        // Alt then ↵ is Alt-Enter (a line break in the composer), and the latch is spent.
        assert_eq!(latch.press_bar(BarKey::Alt), None);
        assert_eq!(
            latch.press_bar(BarKey::Enter),
            Some(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::ALT
            )))
        );
        assert_eq!(latch.alt, LatchState::Off);
        // Ctrl then ↵ is Ctrl-Enter, as from a keyboard.
        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
        assert_eq!(
            latch.press_bar(BarKey::Enter),
            Some(InputEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::CONTROL
            )))
        );
        assert_eq!(latch.ctrl, LatchState::Off);
        // A locked Alt goes with every ↵ and stays.
        assert!(latch.long_press_bar(BarKey::Alt));
        for _ in 0..2 {
            assert_eq!(
                latch.press_bar(BarKey::Enter),
                Some(InputEvent::Key(KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::ALT
                )))
            );
            assert_eq!(latch.alt, LatchState::Locked);
        }
        latch.press_bar(BarKey::Alt);
        assert_eq!(
            latch.press_bar(BarKey::Enter),
            Some(InputEvent::Shell(ShellCommand::Enter))
        );
        assert!(!latch.long_press_bar(BarKey::Enter));
        assert_eq!(BarKey::Enter.fixed_label(), "↵");
        // Between Alt and ← in the fixed order.
        let at = |k| BarKey::FIXED.iter().position(|&f| f == k).unwrap();
        assert_eq!(at(BarKey::Enter), at(BarKey::Alt) + 1);
        assert_eq!(at(BarKey::Left), at(BarKey::Enter) + 1);
    }
}
