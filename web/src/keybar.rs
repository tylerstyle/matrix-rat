//! The HTML key bar and its Ctrl / Alt latch (docs/WEB-PHASE-2.md §3, "The key bar").
//!
//! The bar offers nine fixed-height buttons (`Esc`, `Tab`, `Ctrl`, `Alt`, `←`, `↑`, `↓`,
//! `→`, `☰`) when the primary pointer is coarse (or forced via `mr.keybar` in
//! `localStorage`). `Ctrl` and `Alt` follow a three-state cycle:
//! - one tap latches the modifier for the next key (clears once delivered);
//! - a second tap locks it across keys;
//! - a third tap releases it.
//!
//! `☰` emits `InputEvent::Shell(ShellCommand::Palette)` rather than `Ctrl-P` so it still
//! opens the command palette even if the user rebound its key.

use matrix_rat_engine::engine::{InputEvent, KeyCode, KeyEvent, KeyModifiers, ShellCommand};

use crate::keys::{self, KeyDown};

/// `localStorage` key that overrides the key bar's pointer-coarse auto visibility
/// (`"auto"`, `"always"`, or `"never"`).
pub const STORAGE_KEY: &str = "mr.keybar";

/// When the HTML key bar is shown (docs/WEB-PHASE-2.md §3, "The key bar").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyBarMode {
    /// Shown when the primary pointer is coarse (`matchMedia("(pointer: coarse)")`).
    #[default]
    Auto,
    /// Always shown, even with a fine pointer (desktop).
    Always,
    /// Never shown, even with a coarse pointer.
    Never,
}

impl KeyBarMode {
    /// Parses a stored setting (`"auto"`, `"always"`, `"never"`). Unknown or missing
    /// values fall back to [`KeyBarMode::Auto`].
    pub fn parse(raw: Option<&str>) -> Self {
        let Some(value) = raw else {
            return Self::Auto;
        };
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("always") {
            Self::Always
        } else if trimmed.eq_ignore_ascii_case("never") {
            Self::Never
        } else {
            Self::Auto
        }
    }

    /// Whether the key bar should be visible given `coarse_pointer`.
    pub const fn visible(self, coarse_pointer: bool) -> bool {
        match self {
            Self::Auto => coarse_pointer,
            Self::Always => true,
            Self::Never => false,
        }
    }
}

/// The state of one modifier button (`Ctrl` or `Alt`) on the key bar.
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

    /// Value of the button's `data-state` attribute (`"off"`, `"latched"`, `"locked"`).
    pub const fn data_state(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Latched => "latched",
            Self::Locked => "locked",
        }
    }

    /// Value of the button's `aria-pressed` attribute (`"false"` or `"true"`).
    pub const fn aria_pressed(self) -> &'static str {
        match self {
            Self::Off => "false",
            Self::Latched | Self::Locked => "true",
        }
    }
}

/// The nine buttons of the HTML key bar, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
}

impl BarKey {
    /// Parses a button's `data-key` attribute.
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "esc" => Some(Self::Esc),
            "tab" => Some(Self::Tab),
            "ctrl" => Some(Self::Ctrl),
            "alt" => Some(Self::Alt),
            "left" => Some(Self::Left),
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "right" => Some(Self::Right),
            "palette" => Some(Self::Palette),
            _ => None,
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

    /// Handles a tap on one of the key bar's buttons.
    ///
    /// - `Ctrl` and `Alt` advance their latch/lock state and emit no input event.
    /// - `Palette` (`☰`) clears one-shot latches and emits `ShellCommand::Palette`.
    /// - Every other key (`Esc`, `Tab`, arrows) applies the active bar modifiers, clears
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
            BarKey::Esc => KeyCode::Esc,
            BarKey::Tab => KeyCode::Tab,
            BarKey::Left => KeyCode::Left,
            BarKey::Up => KeyCode::Up,
            BarKey::Down => KeyCode::Down,
            BarKey::Right => KeyCode::Right,
        };
        let modifiers = self.modifiers();
        self.clear_latched();
        Some(InputEvent::Key(KeyEvent::new(code, modifiers)))
    }

    /// Applies any active key-bar modifiers to a `keydown` event, translates it through
    /// [`keys::key_event`], and clears one-shot latches if a real key was produced.
    ///
    /// Lone modifier presses, Meta chords, IME composition, and layout dead keys return
    /// `None` and leave the latch untouched.
    pub fn apply_keydown(&mut self, mut down: KeyDown<'_>) -> Option<KeyEvent> {
        // A plain layout dead key (without physical Alt) belongs to the layout/IME;
        // latching Alt on the bar must not turn it into a macOS Option dead-key chord.
        if down.key == "Dead" && !down.alt {
            return None;
        }
        let bar_mods = self.modifiers();
        if bar_mods.is_empty() {
            return keys::key_event(&down);
        }
        let mut event = if down.alt_graph {
            // Let AltGr resolve the character without Windows' synthetic Ctrl+Alt, then
            // attach the explicitly armed key-bar modifiers.
            let mut ev = keys::key_event(&down)?;
            ev.modifiers |= bar_mods;
            ev
        } else {
            if self.ctrl.is_active() {
                down.ctrl = true;
            }
            if self.alt.is_active() {
                down.alt = true;
            }
            keys::key_event(&down)?
        };
        // Ensure bar modifiers are present even if a special branch did not set them.
        event.modifiers |= bar_mods;
        self.clear_latched();
        Some(event)
    }

    /// Hook for step 15 (`beforeinput` on the native text field): when a bar modifier is
    /// active and a single character is typed on a soft keyboard, turns it into a
    /// modified [`KeyEvent`] and clears one-shot latches so the field cancels insertion.
    ///
    /// Returns `None` when no bar modifier is active or when `data` is not one character.
    /// ASCII letters are lowercased so phone auto-capitalization (e.g. `Ctrl` then `"P"`
    /// at the start of a sentence) still produces `Ctrl-P`.
    pub fn apply_text(&mut self, data: &str) -> Option<KeyEvent> {
        if !self.is_active() {
            return None;
        }
        let mut chars = data.chars();
        let first = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        let modifiers = self.modifiers();
        let ch = if first.is_ascii_alphabetic() {
            first.to_ascii_lowercase()
        } else {
            first
        };
        self.clear_latched();
        Some(KeyEvent::new(KeyCode::Char(ch), modifiers))
    }
}

#[cfg(test)]
mod tests {
    use matrix_rat_engine::engine::{App, ColorScheme, Config, NothingHere, Platform};

    use super::*;
    use crate::storage::{BrowserStorage, MemoryStore};

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;

    fn down<'a>(key: &'a str, code: &'a str) -> KeyDown<'a> {
        KeyDown {
            key,
            code,
            ..KeyDown::default()
        }
    }

    fn browser_app() -> App {
        let storage = Box::new(BrowserStorage::new(MemoryStore::default()));
        let mut app = App::new_in_scheme(
            &Config::default(),
            storage,
            Box::new(NothingHere),
            None,
            ColorScheme::Dark,
        );
        app.set_platform(Platform::Browser);
        app.set_keyboard_enhanced(true);
        app.add_demo_space();
        app
    }

    #[test]
    fn mode_parses_setting_and_respects_pointer_coarseness() {
        assert_eq!(KeyBarMode::parse(None), KeyBarMode::Auto);
        assert_eq!(KeyBarMode::parse(Some("")), KeyBarMode::Auto);
        assert_eq!(KeyBarMode::parse(Some("auto")), KeyBarMode::Auto);
        assert_eq!(KeyBarMode::parse(Some(" always ")), KeyBarMode::Always);
        assert_eq!(KeyBarMode::parse(Some("ALWAYS")), KeyBarMode::Always);
        assert_eq!(KeyBarMode::parse(Some("Never")), KeyBarMode::Never);
        assert_eq!(KeyBarMode::parse(Some("invalid")), KeyBarMode::Auto);

        assert!(!KeyBarMode::Auto.visible(false));
        assert!(KeyBarMode::Auto.visible(true));
        assert!(KeyBarMode::Always.visible(false));
        assert!(KeyBarMode::Always.visible(true));
        assert!(!KeyBarMode::Never.visible(false));
        assert!(!KeyBarMode::Never.visible(true));
    }

    #[test]
    fn latch_cycles_off_latched_locked_off_and_reports_attributes() {
        let mut state = LatchState::Off;
        assert!(!state.is_active());
        assert_eq!(state.data_state(), "off");
        assert_eq!(state.aria_pressed(), "false");

        state = state.tap();
        assert_eq!(state, LatchState::Latched);
        assert!(state.is_active());
        assert_eq!(state.data_state(), "latched");
        assert_eq!(state.aria_pressed(), "true");
        assert_eq!(state.consume(), LatchState::Off);

        state = state.tap();
        assert_eq!(state, LatchState::Locked);
        assert!(state.is_active());
        assert_eq!(state.data_state(), "locked");
        assert_eq!(state.aria_pressed(), "true");
        assert_eq!(state.consume(), LatchState::Locked);

        state = state.tap();
        assert_eq!(state, LatchState::Off);
        assert!(!state.is_active());
    }

    #[test]
    fn bar_key_ids_parse_all_nine_buttons() {
        let all = [
            ("esc", BarKey::Esc),
            ("tab", BarKey::Tab),
            ("ctrl", BarKey::Ctrl),
            ("alt", BarKey::Alt),
            ("left", BarKey::Left),
            ("up", BarKey::Up),
            ("down", BarKey::Down),
            ("right", BarKey::Right),
            ("palette", BarKey::Palette),
        ];
        for (id, expected) in all {
            assert_eq!(BarKey::from_id(id), Some(expected));
        }
        assert_eq!(BarKey::from_id(""), None);
        assert_eq!(BarKey::from_id("enter"), None);
    }

    #[test]
    fn bar_keys_apply_latched_and_locked_modifiers() {
        let mut latch = ModifierLatch::default();
        // Plain bar keys emit unmodified KeyEvents.
        assert_eq!(
            latch.press_bar(BarKey::Esc),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Esc, NONE)))
        );
        assert_eq!(
            latch.press_bar(BarKey::Tab),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Tab, NONE)))
        );

        // Latched Alt + bar Left sends Alt-Left and clears the latch.
        assert_eq!(latch.press_bar(BarKey::Alt), None);
        assert_eq!(latch.alt, LatchState::Latched);
        assert_eq!(
            latch.press_bar(BarKey::Left),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Left, ALT)))
        );
        assert_eq!(latch.alt, LatchState::Off);
        // Subsequent Left is unmodified.
        assert_eq!(
            latch.press_bar(BarKey::Left),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Left, NONE)))
        );

        // Locked Ctrl (2 taps) stays armed across multiple arrows until 3rd tap releases.
        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
        assert_eq!(latch.ctrl, LatchState::Locked);
        assert_eq!(
            latch.press_bar(BarKey::Down),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Down, CTRL)))
        );
        assert_eq!(latch.ctrl, LatchState::Locked);
        assert_eq!(
            latch.press_bar(BarKey::Up),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Up, CTRL)))
        );
        assert_eq!(latch.ctrl, LatchState::Locked);
        // Combining locked Ctrl with latched Alt sends both and clears only Alt.
        assert_eq!(latch.press_bar(BarKey::Alt), None);
        assert_eq!(
            latch.press_bar(BarKey::Right),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Right, CTRL | ALT)))
        );
        assert_eq!(latch.ctrl, LatchState::Locked);
        assert_eq!(latch.alt, LatchState::Off);
        // Third tap releases locked Ctrl.
        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
        assert_eq!(latch.ctrl, LatchState::Off);
    }

    #[test]
    fn palette_button_emits_shell_command_and_clears_latched_not_locked() {
        let mut latch = ModifierLatch::default();
        latch.press_bar(BarKey::Ctrl);
        latch.press_bar(BarKey::Alt);
        latch.press_bar(BarKey::Alt); // Alt locked, Ctrl latched
        assert_eq!(
            latch.press_bar(BarKey::Palette),
            Some(InputEvent::Shell(ShellCommand::Palette))
        );
        assert_eq!(latch.ctrl, LatchState::Off);
        assert_eq!(latch.alt, LatchState::Locked);
    }

    #[test]
    fn keydown_merges_latched_modifiers_and_clears_only_on_real_key() {
        let mut latch = ModifierLatch::default();
        latch.press_bar(BarKey::Ctrl);

        // Lone modifiers, IME, Meta chords and layout dead keys do not consume the latch.
        assert_eq!(latch.apply_keydown(down("Shift", "ShiftLeft")), None);
        assert_eq!(latch.apply_keydown(down("Control", "ControlLeft")), None);
        assert_eq!(
            latch.apply_keydown(KeyDown {
                composing: true,
                ..down("p", "KeyP")
            }),
            None
        );
        assert_eq!(
            latch.apply_keydown(KeyDown {
                meta: true,
                ..down("c", "KeyC")
            }),
            None
        );
        assert_eq!(latch.apply_keydown(down("Dead", "Quote")), None);
        assert_eq!(latch.ctrl, LatchState::Latched);

        // Pressing 'p' produces Ctrl-P and clears the one-shot latch.
        assert_eq!(
            latch.apply_keydown(down("p", "KeyP")),
            Some(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Off);

        // Next 'p' is plain.
        assert_eq!(
            latch.apply_keydown(down("p", "KeyP")),
            Some(KeyEvent::new(KeyCode::Char('p'), NONE))
        );

        // Non-Latin layout with latched Ctrl still resolves via `code`.
        latch.press_bar(BarKey::Ctrl);
        assert_eq!(
            latch.apply_keydown(down("з", "KeyP")),
            Some(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Off);

        // Latched Alt does not turn a plain layout dead key into Option dead-key recovery.
        latch.press_bar(BarKey::Alt);
        assert_eq!(latch.apply_keydown(down("Dead", "KeyE")), None);
        assert_eq!(latch.alt, LatchState::Latched);
        // AltGr character with latched Ctrl keeps the character and applies Ctrl.
        latch.clear_all();
        latch.press_bar(BarKey::Ctrl);
        assert_eq!(
            latch.apply_keydown(KeyDown {
                ctrl: true,
                alt: true,
                alt_graph: true,
                ..down("@", "KeyQ")
            }),
            Some(KeyEvent::new(KeyCode::Char('@'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Off);
    }

    #[test]
    fn apply_text_hook_for_step_15_beforeinput() {
        let mut latch = ModifierLatch::default();
        // Inactive latch lets normal text pass through to the field.
        assert_eq!(latch.apply_text("p"), None);

        // Latched Ctrl + auto-capitalized "P" from phone keyboard -> Ctrl-P and clears.
        latch.press_bar(BarKey::Ctrl);
        assert_eq!(
            latch.apply_text("P"),
            Some(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Off);
        assert_eq!(latch.apply_text("p"), None);

        // Empty or multi-char text leaves latch untouched.
        latch.press_bar(BarKey::Alt);
        assert_eq!(latch.apply_text(""), None);
        assert_eq!(latch.apply_text("ab"), None);
        assert_eq!(latch.alt, LatchState::Latched);

        // Digit with latched Alt -> Alt-1 and clears.
        assert_eq!(
            latch.apply_text("1"),
            Some(KeyEvent::new(KeyCode::Char('1'), ALT))
        );
        assert_eq!(latch.alt, LatchState::Off);

        // Locked Ctrl applies repeatedly until cleared.
        latch.press_bar(BarKey::Ctrl);
        latch.press_bar(BarKey::Ctrl);
        assert_eq!(
            latch.apply_text("f"),
            Some(KeyEvent::new(KeyCode::Char('f'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Locked);
        latch.clear_all();
        assert_eq!(latch.ctrl, LatchState::Off);
    }

    #[test]
    fn latched_ctrl_p_opens_browser_palette_and_clears_for_plain_typing() {
        let mut app = browser_app();
        let mut latch = ModifierLatch::default();

        // Tap Ctrl, then press 'p' -> accepted by App::binds and opens the palette.
        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
        let open = latch.apply_keydown(down("p", "KeyP")).unwrap();
        assert!(keys::accepts(open, app.binds(open)));
        app.on_event(InputEvent::Key(open));
        assert_eq!(latch.ctrl, LatchState::Off);
        assert_eq!(
            app.text_focus().map(|focus| focus.label()),
            Some("Find a command")
        );

        // Next 'p' types into the palette filter without Ctrl.
        let plain = latch.apply_keydown(down("p", "KeyP")).unwrap();
        assert!(keys::accepts(plain, app.binds(plain)));
        app.on_event(InputEvent::Key(plain));
        assert_eq!(
            app.text_focus().map(|focus| focus.text().to_owned()),
            Some("p".to_owned())
        );

        // Bar Esc closes the palette.
        let esc = latch.press_bar(BarKey::Esc).unwrap();
        app.on_event(esc);
        assert_ne!(
            app.text_focus().map(|focus| focus.label()),
            Some("Find a command")
        );

        // Bar ☰ opens the palette directly via ShellCommand::Palette.
        let palette = latch.press_bar(BarKey::Palette).unwrap();
        app.on_event(palette);
        assert_eq!(
            app.text_focus().map(|focus| focus.label()),
            Some("Find a command")
        );
    }
}
