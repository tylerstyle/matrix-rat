//! Visibility setting (`mr.keybar`) and browser keyboard / `beforeinput` integration for
//! the engine-drawn phone key bar (`☰ Esc Tab Ctrl Alt ↵ ← ↑ ↓ → Paste`).
//!
//! The key bar itself and its [`ModifierLatch`] state machine live in `matrix-rat-engine`
//! (`ui::keybar` / `HitId::KeyBar`); this module translates browser `keydown` and
//! `beforeinput` events against the active latch.

pub use matrix_rat_engine::engine::{BarKey, LatchState, ModifierLatch};
use matrix_rat_engine::engine::{KeyCode, KeyEvent};

use crate::keys::{self, KeyDown};

/// `localStorage` key that overrides the key bar's pointer-coarse auto visibility
/// (`"auto"`, `"always"`, or `"never"`).
pub const STORAGE_KEY: &str = "mr.keybar";

/// When the engine-drawn key bar row is shown (docs/developers/WEB-PHASE-2.md §3, Task 129).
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

    /// Whether the key bar row should be drawn given `coarse_pointer`.
    pub const fn visible(self, coarse_pointer: bool) -> bool {
        match self {
            Self::Auto => coarse_pointer,
            Self::Always => true,
            Self::Never => false,
        }
    }
}

/// Applies any active key-bar modifiers to a `keydown` event, translates it through
/// [`keys::key_event`], and clears one-shot latches if a real key was produced.
///
/// Lone modifier presses, Meta chords, IME composition, and layout dead keys return
/// `None` and leave the latch untouched.
pub fn apply_keydown(latch: &mut ModifierLatch, mut down: KeyDown<'_>) -> Option<KeyEvent> {
    // A plain layout dead key (without physical Alt) belongs to the layout/IME;
    // latching Alt on the bar must not turn it into a macOS Option dead-key chord.
    if down.key == "Dead" && !down.alt {
        return None;
    }
    let bar_mods = latch.modifiers();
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
        if latch.ctrl.is_active() {
            down.ctrl = true;
        }
        if latch.alt.is_active() {
            down.alt = true;
        }
        keys::key_event(&down)?
    };
    // Ensure bar modifiers are present even if a special branch did not set them.
    event.modifiers |= bar_mods;
    latch.clear_latched();
    Some(event)
}

/// Hook for `beforeinput` on the native text field: when a bar modifier is active and a
/// single character is typed on a soft keyboard, turns it into a modified [`KeyEvent`]
/// and clears one-shot latches so the field cancels insertion.
///
/// Returns `None` when no bar modifier is active or when `data` is not one character.
/// ASCII letters are lowercased so phone auto-capitalization (e.g. `Ctrl` then `"P"` at
/// the start of a sentence) still produces `Ctrl-P`.
pub fn apply_text(latch: &mut ModifierLatch, data: &str) -> Option<KeyEvent> {
    if !latch.is_active() {
        return None;
    }
    let mut chars = data.chars();
    let first = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let modifiers = latch.modifiers();
    let ch = if first.is_ascii_alphabetic() {
        first.to_ascii_lowercase()
    } else {
        first
    };
    latch.clear_latched();
    Some(KeyEvent::new(KeyCode::Char(ch), modifiers))
}

#[cfg(test)]
mod tests {
    use matrix_rat_engine::engine::{
        App, ColorScheme, Config, InputEvent, KeyModifiers, NothingHere, Platform, ShellCommand,
    };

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
    fn bar_keys_apply_latched_and_locked_modifiers() {
        let mut latch = ModifierLatch::default();
        assert_eq!(
            latch.press_bar(BarKey::Esc),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Esc, NONE)))
        );
        assert_eq!(
            latch.press_bar(BarKey::Tab),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Tab, NONE)))
        );

        assert_eq!(latch.press_bar(BarKey::Alt), None);
        assert_eq!(latch.alt, LatchState::Latched);
        assert_eq!(
            latch.press_bar(BarKey::Left),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Left, ALT)))
        );
        assert_eq!(latch.alt, LatchState::Off);
        assert_eq!(
            latch.press_bar(BarKey::Left),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Left, NONE)))
        );

        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
        assert_eq!(latch.ctrl, LatchState::Latched);
        // Second short tap cancels the latch instead of locking.
        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
        assert_eq!(latch.ctrl, LatchState::Off);
        // Long-press locks across keys; tapping releases.
        assert!(latch.long_press_bar(BarKey::Ctrl));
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
        assert_eq!(latch.press_bar(BarKey::Alt), None);
        assert_eq!(
            latch.press_bar(BarKey::Right),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Right, CTRL | ALT)))
        );
        assert_eq!(latch.ctrl, LatchState::Locked);
        assert_eq!(latch.alt, LatchState::Off);
        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
        assert_eq!(latch.ctrl, LatchState::Off);

        // ↵ alone is the engine's own command (in the message box it follows "Enter on
        // phones"); with a modifier on it is that Enter chord.
        assert_eq!(
            latch.press_bar(BarKey::Enter),
            Some(InputEvent::Shell(ShellCommand::Enter))
        );
        assert_eq!(latch.press_bar(BarKey::Alt), None);
        assert_eq!(
            latch.press_bar(BarKey::Enter),
            Some(InputEvent::Key(KeyEvent::new(KeyCode::Enter, ALT)))
        );
        assert_eq!(latch.alt, LatchState::Off);
    }

    #[test]
    fn palette_and_paste_emit_shell_commands_and_clear_latched_not_locked() {
        let mut latch = ModifierLatch::default();
        latch.press_bar(BarKey::Ctrl);
        assert!(latch.long_press_bar(BarKey::Alt));
        assert_eq!(
            latch.press_bar(BarKey::Palette),
            Some(InputEvent::Shell(ShellCommand::Palette))
        );
        assert_eq!(latch.ctrl, LatchState::Off);
        assert_eq!(latch.alt, LatchState::Locked);

        latch.press_bar(BarKey::Ctrl);
        assert_eq!(
            latch.press_bar(BarKey::Paste),
            Some(InputEvent::Shell(ShellCommand::Paste))
        );
        assert_eq!(latch.ctrl, LatchState::Off);
        assert_eq!(latch.alt, LatchState::Locked);
    }

    #[test]
    fn keydown_merges_latched_modifiers_and_clears_only_on_real_key() {
        let mut latch = ModifierLatch::default();
        latch.press_bar(BarKey::Ctrl);

        assert_eq!(apply_keydown(&mut latch, down("Shift", "ShiftLeft")), None);
        assert_eq!(
            apply_keydown(&mut latch, down("Control", "ControlLeft")),
            None
        );
        assert_eq!(
            apply_keydown(
                &mut latch,
                KeyDown {
                    composing: true,
                    ..down("p", "KeyP")
                }
            ),
            None
        );
        assert_eq!(
            apply_keydown(
                &mut latch,
                KeyDown {
                    meta: true,
                    ..down("c", "KeyC")
                }
            ),
            None
        );
        assert_eq!(apply_keydown(&mut latch, down("Dead", "Quote")), None);
        assert_eq!(latch.ctrl, LatchState::Latched);

        assert_eq!(
            apply_keydown(&mut latch, down("p", "KeyP")),
            Some(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Off);

        assert_eq!(
            apply_keydown(&mut latch, down("p", "KeyP")),
            Some(KeyEvent::new(KeyCode::Char('p'), NONE))
        );

        latch.press_bar(BarKey::Ctrl);
        assert_eq!(
            apply_keydown(&mut latch, down("з", "KeyP")),
            Some(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Off);

        latch.press_bar(BarKey::Alt);
        assert_eq!(apply_keydown(&mut latch, down("Dead", "KeyE")), None);
        assert_eq!(latch.alt, LatchState::Latched);

        latch.clear_all();
        latch.press_bar(BarKey::Ctrl);
        assert_eq!(
            apply_keydown(
                &mut latch,
                KeyDown {
                    ctrl: true,
                    alt: true,
                    alt_graph: true,
                    ..down("@", "KeyQ")
                }
            ),
            Some(KeyEvent::new(KeyCode::Char('@'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Off);
    }

    #[test]
    fn apply_text_hook_for_step_15_beforeinput() {
        let mut latch = ModifierLatch::default();
        assert_eq!(apply_text(&mut latch, "p"), None);

        latch.press_bar(BarKey::Ctrl);
        assert_eq!(
            apply_text(&mut latch, "P"),
            Some(KeyEvent::new(KeyCode::Char('p'), CTRL))
        );
        assert_eq!(latch.ctrl, LatchState::Off);
        assert_eq!(apply_text(&mut latch, "p"), None);

        latch.press_bar(BarKey::Alt);
        assert_eq!(apply_text(&mut latch, ""), None);
        assert_eq!(apply_text(&mut latch, "ab"), None);
        assert_eq!(latch.alt, LatchState::Latched);

        assert_eq!(
            apply_text(&mut latch, "1"),
            Some(KeyEvent::new(KeyCode::Char('1'), ALT))
        );
        assert_eq!(latch.alt, LatchState::Off);

        assert!(latch.long_press_bar(BarKey::Ctrl));
        assert_eq!(
            apply_text(&mut latch, "f"),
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

        assert_eq!(latch.press_bar(BarKey::Ctrl), None);
        let open = apply_keydown(&mut latch, down("p", "KeyP")).unwrap();
        assert!(keys::accepts(open, app.binds(open)));
        app.on_event(InputEvent::Key(open));
        assert_eq!(latch.ctrl, LatchState::Off);
        assert_eq!(
            app.text_focus().map(|focus| focus.label()),
            Some("Find a command")
        );

        let plain = apply_keydown(&mut latch, down("p", "KeyP")).unwrap();
        assert!(keys::accepts(plain, app.binds(plain)));
        app.on_event(InputEvent::Key(plain));
        assert_eq!(
            app.text_focus().map(|focus| focus.text().to_owned()),
            Some("p".to_owned())
        );

        let esc = latch.press_bar(BarKey::Esc).unwrap();
        app.on_event(esc);
        assert_ne!(
            app.text_focus().map(|focus| focus.label()),
            Some("Find a command")
        );

        let palette = latch.press_bar(BarKey::Palette).unwrap();
        app.on_event(palette);
        assert_eq!(
            app.text_focus().map(|focus| focus.label()),
            Some("Find a command")
        );
    }
}
