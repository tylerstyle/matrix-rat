//! The keyboard: a `keydown` event, field by field, into the engine's key
//! (docs/developers/WEB-PHASE-2.md §2, "Keys and mouse"), as a terminal would have sent it.
//!
//! Whether a translated key stops the browser's own action (`preventDefault`) and goes to
//! the app is decided by [`accepts`] together with the engine's `App::binds`: only keys
//! bound in the current screen to an action not hidden in the browser (plus plain typing
//! and navigation) are taken, while paste chords (`Ctrl-V` / `Ctrl-Shift-V`) always stay
//! with the browser so the `paste` event fires.

use matrix_rat_engine::engine::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// What a `keydown` event says (`KeyboardEvent`). No `Debug`: `key` is what was typed,
/// and that can be a password.
#[derive(Clone, Copy, Default)]
pub struct KeyDown<'a> {
    /// `key`: the character typed, or the key's name ("Enter", "ArrowUp", "Dead").
    pub key: &'a str,
    /// `code`: the key's place on the keyboard ("KeyR", "Digit1"), whatever the layout
    /// makes of it.
    pub code: &'a str,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    /// `getModifierState("AltGraph")`: AltGr is held. On Windows it comes with Ctrl and
    /// Alt held too.
    pub alt_graph: bool,
    /// `isComposing`: an input method is composing.
    pub composing: bool,
    /// `keyCode`: 229 while an input method has the key.
    pub key_code: u32,
    /// `repeat`: the key is held down.
    pub repeat: bool,
}

/// Whether a `keydown` proves a real keyboard: a key or a chord that the keyboard on the screen of
/// an iPhone or iPad does not have. (On other phones some have arrows; who asks has to know where:
/// [`crate::viewport::KeyboardTracker::real_key`].) Letters and Enter prove nothing (an iPhone's keyboard sends them with the same `key`, `code`
/// and `keyCode`), Shift neither, nor Tab, which the keyboard of a large iPad has, nor what an
/// input method is busy with.
pub fn only_on_a_real_keyboard(down: &KeyDown) -> bool {
    if down.composing || down.key_code == 229 {
        return false;
    }
    let function_key = down.key.strip_prefix('F').is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit())
    });
    down.ctrl
        || down.meta
        || function_key
        || matches!(
            down.key,
            "ArrowLeft"
                | "ArrowRight"
                | "ArrowUp"
                | "ArrowDown"
                | "Escape"
                | "Home"
                | "End"
                | "PageUp"
                | "PageDown"
                | "Control"
                | "Meta"
        )
}

/// The engine's key for a `keydown`, or `None` where the key cannot be an app key (IME
/// composition, Meta chords, lone modifiers, media keys). Whether the browser's own
/// action is stopped (`preventDefault`) and the key delivered is decided by [`accepts`]
/// with the engine's `App::binds`.
///
/// - Input methods (`Process`, `keyCode` 229, `isComposing`, and non-Alt `Dead`) are
///   skipped: they go through the text field.
/// - macOS's Option dead keys (Option-E, -U, -N, -I send `key` `"Dead"` with `altKey`,
///   no AltGr and no active composition, and on Chromium also `keyCode` 229) are recovered
///   from `code` as Alt with that letter.
/// - Meta (Cmd) chords stay the browser's: copy, paste, tabs.
/// - Ctrl with a letter is the lower-case letter with `CONTROL`, also where the layout
///   puts another letter there (Ctrl-C on a Russian layout).
/// - Alt with a Latin letter or a digit in `key` is that, in lower case (Alt-A on an
///   AZERTY keyboard, where A is on `KeyQ`); with any other character it is taken from
///   `code`: macOS puts the character the Option key composes into `key` (Option-R
///   gives "®"), another script its own letter.
/// - AltGr is the character it makes, with no Ctrl or Alt.
/// - Shift stays on a character, as a terminal reports it (the key map ignores it there);
///   Shift-Tab is `BackTab`.
pub fn key_event(down: &KeyDown) -> Option<KeyEvent> {
    if down.meta || down.composing || matches!(down.key, "Process" | "Unidentified" | "") {
        return None;
    }
    let (code, modifiers) = if down.key == "Dead" {
        // macOS Option-E, -U, -N and -I start a dead-key accent, sending `key == "Dead"`
        // with `altKey` (and `keyCode == 229` in Chromium) while `isComposing` is false.
        // Without Alt, or with Ctrl / AltGr, a dead key belongs to the layout / IME.
        if down.alt && !down.ctrl && !down.alt_graph {
            (KeyCode::Char(from_code(down.code)?), held(down))
        } else {
            return None;
        }
    } else if down.key_code == 229 {
        return None;
    } else {
        match single_char(down.key) {
            Some(typed) => char_key(down, typed),
            None => {
                let code = named(down.key)?;
                if code == KeyCode::Tab && down.shift {
                    (KeyCode::BackTab, held(down))
                } else {
                    (code, held(down))
                }
            }
        }
    };
    let kind = if down.repeat {
        KeyEventKind::Repeat
    } else {
        KeyEventKind::Press
    };
    Some(KeyEvent {
        code,
        modifiers,
        kind,
    })
}

/// Whether `event` is a browser paste chord (`Ctrl-V`, `Ctrl-Shift-V`, or `Shift-Insert`),
/// which must never be prevented so the browser fires the `paste` event. `Cmd-V` is already
/// skipped by [`key_event`] via `meta`.
pub fn is_paste(event: KeyEvent) -> bool {
    let ctrl_v = event.modifiers.contains(KeyModifiers::CONTROL)
        && !event.modifiers.contains(KeyModifiers::ALT)
        && matches!(event.code, KeyCode::Char('v' | 'V'));
    let shift_insert = event.code == KeyCode::Insert && event.modifiers == KeyModifiers::SHIFT;
    ctrl_v || shift_insert
}

/// Whether `event` is a `Ctrl-Shift-<character>` chord (DevTools inspector/console,
/// private/incognito window, bookmarks bar, hard reload). `matrix-rat` does not bind
/// `Ctrl-Shift` character chords (`keymap::normalize` strips Shift on characters), so
/// leaving them to the browser prevents `Ctrl-Shift-K` or `Ctrl-Shift-C` from triggering
/// `Ctrl-K` / `Ctrl-C`.
fn is_ctrl_shift_char(event: KeyEvent) -> bool {
    event.modifiers.contains(KeyModifiers::CONTROL)
        && event.modifiers.contains(KeyModifiers::SHIFT)
        && !event.modifiers.contains(KeyModifiers::ALT)
        && matches!(event.code, KeyCode::Char(_))
}

/// Whether the shell calls `preventDefault` and delivers `event` to the engine: only when
/// the engine binds it in the current screen (`bound`, from `App::binds`), and it is
/// neither a paste chord nor a browser `Ctrl-Shift-<char>` chord.
pub fn accepts(event: KeyEvent, bound: bool) -> bool {
    bound && !is_paste(event) && !is_ctrl_shift_char(event)
}

/// What a `keydown` on the top bar's Reload button (`#bar-reload`) means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadButtonKey {
    /// Enter or Space, with no Ctrl, Alt or Meta: the button's own, so the browser
    /// presses it (the app does not see the key, and nothing is sent to the chat).
    Activate,
    /// Escape, with no Ctrl, Alt or Meta: the button lets go of the focus; the app does
    /// not see the key.
    Blur,
    /// Any other key: as it would be anywhere else on the page.
    Pass,
}

/// How a `keydown` is treated while the Reload button has the keyboard focus.
pub fn reload_button_key(key: &str, ctrl: bool, alt: bool, meta: bool) -> ReloadButtonKey {
    if ctrl || alt || meta {
        return ReloadButtonKey::Pass;
    }
    match key {
        "Enter" | " " => ReloadButtonKey::Activate,
        "Escape" | "Esc" => ReloadButtonKey::Blur,
        _ => ReloadButtonKey::Pass,
    }
}

/// The one character `key` is, if it is one (not a key's name such as "Enter").
fn single_char(key: &str) -> Option<char> {
    let mut chars = key.chars();
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

/// A character key with its modifiers.
fn char_key(down: &KeyDown, typed: char) -> (KeyCode, KeyModifiers) {
    if down.alt_graph {
        let shift = if down.shift {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        return (KeyCode::Char(typed), shift);
    }
    let modifiers = held(down);
    let typed = if down.alt {
        Some(typed)
            .filter(char::is_ascii_alphanumeric)
            .map(|typed| typed.to_ascii_lowercase())
            .or_else(|| from_code(down.code))
            .unwrap_or(typed)
    } else if down.ctrl {
        letter(down).unwrap_or(typed)
    } else {
        typed
    };
    (KeyCode::Char(typed), modifiers)
}

/// The lower-case Latin letter of a key: what `key` says, or else where it is on the
/// keyboard (another script's letter).
fn letter(down: &KeyDown) -> Option<char> {
    single_char(down.key)
        .filter(char::is_ascii_alphabetic)
        .map(|typed| typed.to_ascii_lowercase())
        .or_else(|| from_code(down.code).filter(char::is_ascii_alphabetic))
}

/// The letter or digit printed on a key, by its place: "KeyR" is `r`, "Digit1" is `1`.
fn from_code(code: &str) -> Option<char> {
    let typed = code
        .strip_prefix("Key")
        .or_else(|| code.strip_prefix("Digit"))
        .and_then(single_char)?;
    typed
        .is_ascii_alphanumeric()
        .then(|| typed.to_ascii_lowercase())
}

/// The modifiers held, as the engine names them.
fn held(down: &KeyDown) -> KeyModifiers {
    let mut modifiers = KeyModifiers::NONE;
    for (on, flag) in [
        (down.shift, KeyModifiers::SHIFT),
        (down.ctrl, KeyModifiers::CONTROL),
        (down.alt, KeyModifiers::ALT),
    ] {
        if on {
            modifiers |= flag;
        }
    }
    modifiers
}

/// A key with a name, as the terminal knows it; `None` for those the app has no use for
/// (the modifiers on their own, Caps Lock, media keys), which stay the browser's.
fn named(key: &str) -> Option<KeyCode> {
    let code = match key {
        "Enter" => KeyCode::Enter,
        "Tab" => KeyCode::Tab,
        "Backspace" => KeyCode::Backspace,
        "Escape" | "Esc" => KeyCode::Esc,
        "ArrowLeft" | "Left" => KeyCode::Left,
        "ArrowRight" | "Right" => KeyCode::Right,
        "ArrowUp" | "Up" => KeyCode::Up,
        "ArrowDown" | "Down" => KeyCode::Down,
        "Home" => KeyCode::Home,
        "End" => KeyCode::End,
        "PageUp" => KeyCode::PageUp,
        "PageDown" => KeyCode::PageDown,
        "Delete" | "Del" => KeyCode::Delete,
        "Insert" => KeyCode::Insert,
        "ContextMenu" => KeyCode::Menu,
        "Pause" => KeyCode::Pause,
        "PrintScreen" => KeyCode::PrintScreen,
        // The keypad's 5 with Num Lock off.
        "Clear" => KeyCode::KeypadBegin,
        other => {
            let number: u8 = other.strip_prefix('F')?.parse().ok()?;
            if !(1..=24).contains(&number) {
                return None;
            }
            KeyCode::F(number)
        }
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use matrix_rat_engine::engine::{App, ColorScheme, Config, NothingHere, Platform};

    use super::*;
    use crate::storage::{BrowserStorage, MemoryStore};

    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;

    fn down<'a>(key: &'a str, code: &'a str) -> KeyDown<'a> {
        KeyDown {
            key,
            code,
            ..KeyDown::default()
        }
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> Option<KeyEvent> {
        Some(KeyEvent::new(code, modifiers))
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
        app.add_demo_space();
        app
    }

    #[test]
    fn characters_come_as_typed_with_shift_as_a_terminal_reports_it() {
        assert_eq!(
            key_event(&down("a", "KeyA")),
            press(KeyCode::Char('a'), NONE)
        );
        let shifted = KeyDown {
            shift: true,
            ..down("A", "KeyA")
        };
        assert_eq!(key_event(&shifted), press(KeyCode::Char('A'), SHIFT));
        let question = KeyDown {
            shift: true,
            ..down("?", "Slash")
        };
        assert_eq!(key_event(&question), press(KeyCode::Char('?'), SHIFT));
        assert_eq!(
            key_event(&down(" ", "Space")),
            press(KeyCode::Char(' '), NONE)
        );
        assert_eq!(
            key_event(&down("ü", "BracketLeft")),
            press(KeyCode::Char('ü'), NONE)
        );
        // Caps Lock without Shift: the capital, as typed.
        assert_eq!(
            key_event(&down("Q", "KeyQ")),
            press(KeyCode::Char('Q'), NONE)
        );
    }

    #[test]
    fn named_keys_are_the_terminals_and_shift_tab_is_backtab() {
        for (key, code) in [
            ("Enter", KeyCode::Enter),
            ("Tab", KeyCode::Tab),
            ("Backspace", KeyCode::Backspace),
            ("Escape", KeyCode::Esc),
            ("ArrowLeft", KeyCode::Left),
            ("ArrowRight", KeyCode::Right),
            ("ArrowUp", KeyCode::Up),
            ("ArrowDown", KeyCode::Down),
            ("Home", KeyCode::Home),
            ("End", KeyCode::End),
            ("PageUp", KeyCode::PageUp),
            ("PageDown", KeyCode::PageDown),
            ("Delete", KeyCode::Delete),
            ("Insert", KeyCode::Insert),
            ("ContextMenu", KeyCode::Menu),
            ("F1", KeyCode::F(1)),
            ("F4", KeyCode::F(4)),
            ("F5", KeyCode::F(5)),
            ("F12", KeyCode::F(12)),
            ("F24", KeyCode::F(24)),
        ] {
            assert_eq!(key_event(&down(key, key)), press(code, NONE), "{key}");
        }
        let back = KeyDown {
            shift: true,
            ..down("Tab", "Tab")
        };
        assert_eq!(key_event(&back), press(KeyCode::BackTab, SHIFT));
        let shift_enter = KeyDown {
            shift: true,
            ..down("Enter", "Enter")
        };
        assert_eq!(key_event(&shift_enter), press(KeyCode::Enter, SHIFT));
        let alt_left = KeyDown {
            alt: true,
            ..down("ArrowLeft", "ArrowLeft")
        };
        assert_eq!(key_event(&alt_left), press(KeyCode::Left, ALT));
        let ctrl_up = KeyDown {
            ctrl: true,
            ..down("ArrowUp", "ArrowUp")
        };
        assert_eq!(key_event(&ctrl_up), press(KeyCode::Up, CTRL));
    }

    #[test]
    fn ctrl_with_a_letter_is_the_lower_case_letter_on_any_layout() {
        let ctrl = |key, code| KeyDown {
            ctrl: true,
            ..down(key, code)
        };
        assert_eq!(
            key_event(&ctrl("p", "KeyP")),
            press(KeyCode::Char('p'), CTRL)
        );
        assert_eq!(
            key_event(&ctrl("k", "KeyK")),
            press(KeyCode::Char('k'), CTRL)
        );
        let shifted = KeyDown {
            shift: true,
            ..ctrl("P", "KeyP")
        };
        assert_eq!(key_event(&shifted), press(KeyCode::Char('p'), CTRL | SHIFT));
        // A Russian layout: the key of P types "з".
        assert_eq!(
            key_event(&ctrl("з", "KeyP")),
            press(KeyCode::Char('p'), CTRL)
        );
        // AZERTY: the letter is what the layout says, not the place.
        assert_eq!(
            key_event(&ctrl("a", "KeyQ")),
            press(KeyCode::Char('a'), CTRL)
        );
        assert_eq!(
            key_event(&ctrl(" ", "Space")),
            press(KeyCode::Char(' '), CTRL)
        );
    }

    #[test]
    fn alt_with_a_letter_or_digit_is_the_layouts_or_else_the_keys_place() {
        let alt = |key, code| KeyDown {
            alt: true,
            ..down(key, code)
        };
        // macOS: Option-R types "®", Option-1 "¡".
        assert_eq!(key_event(&alt("®", "KeyR")), press(KeyCode::Char('r'), ALT));
        assert_eq!(
            key_event(&alt("¡", "Digit1")),
            press(KeyCode::Char('1'), ALT)
        );
        assert_eq!(key_event(&alt("u", "KeyU")), press(KeyCode::Char('u'), ALT));
        let shifted = KeyDown {
            shift: true,
            ..alt("R", "KeyR")
        };
        assert_eq!(key_event(&shifted), press(KeyCode::Char('r'), ALT | SHIFT));
        // AZERTY: A is where QWERTY has Q, and Alt-A is Alt-A (attach), not Alt-Q.
        assert_eq!(key_event(&alt("a", "KeyQ")), press(KeyCode::Char('a'), ALT));
        // Dvorak: R is on KeyO.
        assert_eq!(key_event(&alt("r", "KeyO")), press(KeyCode::Char('r'), ALT));
        // AZERTY's digits are on Shift: Alt and the 1 key types "&", and is Alt-1.
        assert_eq!(
            key_event(&alt("&", "Digit1")),
            press(KeyCode::Char('1'), ALT)
        );
        // Russian: the letter on KeyR is "к", and Alt with it is Alt-R.
        assert_eq!(key_event(&alt("к", "KeyR")), press(KeyCode::Char('r'), ALT));
        // Not a letter or digit: as typed.
        assert_eq!(
            key_event(&alt(".", "Period")),
            press(KeyCode::Char('.'), ALT)
        );
    }

    #[test]
    fn macos_option_dead_keys_resolve_from_code() {
        for (code, expected) in [
            ("KeyE", 'e'),
            ("KeyU", 'u'),
            ("KeyN", 'n'),
            ("KeyI", 'i'),
            ("Digit1", '1'),
        ] {
            let mac = KeyDown {
                alt: true,
                ..down("Dead", code)
            };
            assert_eq!(
                key_event(&mac),
                press(KeyCode::Char(expected), ALT),
                "{code}"
            );
            // Chromium on macOS also sets keyCode = 229 on dead keys while isComposing is false.
            let mac_chrome = KeyDown {
                key_code: 229,
                ..mac
            };
            assert_eq!(
                key_event(&mac_chrome),
                press(KeyCode::Char(expected), ALT),
                "chromium {code}"
            );
        }
        // Non-alphanumeric dead key (Option-`) is not an Alt-letter chord.
        assert_eq!(
            key_event(&KeyDown {
                alt: true,
                ..down("Dead", "Backquote")
            }),
            None
        );
        // AltGr, Ctrl+Alt (Windows AltGr fallback), or active IME composition stays skipped.
        assert_eq!(
            key_event(&KeyDown {
                alt: true,
                alt_graph: true,
                ..down("Dead", "KeyE")
            }),
            None
        );
        assert_eq!(
            key_event(&KeyDown {
                ctrl: true,
                alt: true,
                ..down("Dead", "KeyE")
            }),
            None
        );
        assert_eq!(
            key_event(&KeyDown {
                alt: true,
                composing: true,
                ..down("Dead", "KeyE")
            }),
            None
        );
        // Plain dead key without Alt stays skipped.
        assert_eq!(key_event(&down("Dead", "Quote")), None);
    }

    #[test]
    fn altgr_is_the_character_it_makes() {
        // Windows: AltGr comes with Ctrl and Alt.
        let windows = KeyDown {
            ctrl: true,
            alt: true,
            alt_graph: true,
            ..down("@", "KeyQ")
        };
        assert_eq!(key_event(&windows), press(KeyCode::Char('@'), NONE));
        // Linux: AltGr alone.
        let linux = KeyDown {
            alt_graph: true,
            ..down("€", "KeyE")
        };
        assert_eq!(key_event(&linux), press(KeyCode::Char('€'), NONE));
        // Ctrl and Alt without AltGr are a chord.
        let chord = KeyDown {
            ctrl: true,
            alt: true,
            ..down("q", "KeyQ")
        };
        assert_eq!(key_event(&chord), press(KeyCode::Char('q'), CTRL | ALT));
    }

    #[test]
    fn input_methods_meta_and_lone_modifiers_are_not_the_apps() {
        assert_eq!(key_event(&down("Dead", "Quote")), None);
        assert_eq!(key_event(&down("Process", "KeyA")), None);
        assert_eq!(key_event(&down("Unidentified", "")), None);
        let ime = KeyDown {
            key_code: 229,
            ..down("a", "KeyA")
        };
        assert_eq!(key_event(&ime), None);
        let composing = KeyDown {
            composing: true,
            ..down("a", "KeyA")
        };
        assert_eq!(key_event(&composing), None);
        let copy = KeyDown {
            meta: true,
            ..down("c", "KeyC")
        };
        assert_eq!(key_event(&copy), None);
        let paste = KeyDown {
            meta: true,
            ..down("v", "KeyV")
        };
        assert_eq!(key_event(&paste), None);
        for key in [
            "Shift", "Control", "Alt", "Meta", "AltGraph", "CapsLock", "NumLock",
        ] {
            assert_eq!(key_event(&down(key, key)), None, "{key}");
        }
        assert_eq!(key_event(&down("AudioVolumeUp", "AudioVolumeUp")), None);
    }

    #[test]
    fn paste_chords_stay_the_browsers_even_if_bound() {
        let ctrl_v = key_event(&KeyDown {
            ctrl: true,
            ..down("v", "KeyV")
        })
        .unwrap();
        let ctrl_shift_v = key_event(&KeyDown {
            ctrl: true,
            shift: true,
            ..down("V", "KeyV")
        })
        .unwrap();
        let shift_insert = key_event(&KeyDown {
            shift: true,
            ..down("Insert", "Insert")
        })
        .unwrap();
        assert!(is_paste(ctrl_v));
        assert!(is_paste(ctrl_shift_v));
        assert!(is_paste(shift_insert));
        assert!(!accepts(ctrl_v, true));
        assert!(!accepts(ctrl_shift_v, true));
        assert!(!accepts(shift_insert, true));
        // Alt-V is not Ctrl-V.
        let alt_v = key_event(&KeyDown {
            alt: true,
            ..down("v", "KeyV")
        })
        .unwrap();
        assert!(!is_paste(alt_v));
    }

    #[test]
    fn engine_binds_decides_what_the_browser_keeps() {
        let mut app = browser_app();
        // Put text in the composer so Ctrl-C is bound, proving Ctrl-Shift-C still stays
        // the browser's (DevTools inspector) and never clears the draft.
        app.on_event(matrix_rat_engine::engine::InputEvent::Paste("draft".into()));
        let taken = |d: KeyDown<'_>| key_event(&d).is_some_and(|ev| accepts(ev, app.binds(ev)));
        let ctrl = |key, code| KeyDown {
            ctrl: true,
            ..down(key, code)
        };
        let alt = |key, code| KeyDown {
            alt: true,
            ..down(key, code)
        };

        // Bound to visible browser actions: prevented and sent to the app.
        for app_key in [
            ctrl("p", "KeyP"),
            ctrl("f", "KeyF"),
            ctrl("k", "KeyK"),
            ctrl("c", "KeyC"),
            alt("ArrowLeft", "ArrowLeft"),
            alt("ArrowRight", "ArrowRight"),
            alt("ArrowUp", "ArrowUp"),
            alt("ArrowDown", "ArrowDown"),
            down("F1", "F1"),
            down("F2", "F2"),
            down("F4", "F4"),
            down("a", "KeyA"),
            down("Tab", "Tab"),
            down(" ", "Space"),
        ] {
            assert!(taken(app_key), "expected app to take {}", app_key.key);
        }

        // Hidden in the browser (Ctrl-G, Ctrl-Q, Ctrl-Z), unbound browser chords
        // (reload, address bar, zoom, tabs, DevTools, F5/F11/F12, Ctrl-Shift letters),
        // and paste (Ctrl-V, Ctrl-Shift-V, Shift-Insert) stay the browser's.
        for browser_key in [
            ctrl("g", "KeyG"),
            ctrl("q", "KeyQ"),
            ctrl("z", "KeyZ"),
            ctrl("r", "KeyR"),
            ctrl("l", "KeyL"),
            ctrl("v", "KeyV"),
            KeyDown {
                shift: true,
                ..ctrl("V", "KeyV")
            },
            KeyDown {
                shift: true,
                ..down("Insert", "Insert")
            },
            ctrl("+", "Equal"),
            ctrl("=", "Equal"),
            ctrl("-", "Minus"),
            ctrl("0", "Digit0"),
            ctrl("Tab", "Tab"),
            ctrl("PageDown", "PageDown"),
            KeyDown {
                shift: true,
                ..ctrl("I", "KeyI")
            },
            KeyDown {
                shift: true,
                ..ctrl("J", "KeyJ")
            },
            KeyDown {
                shift: true,
                ..ctrl("C", "KeyC")
            },
            KeyDown {
                shift: true,
                ..ctrl("K", "KeyK")
            },
            KeyDown {
                shift: true,
                ..ctrl("P", "KeyP")
            },
            down("F5", "F5"),
            down("F11", "F11"),
            down("F12", "F12"),
            down("PrintScreen", "PrintScreen"),
        ] {
            assert!(
                !taken(browser_key),
                "expected browser to keep {}",
                browser_key.key
            );
        }
    }

    #[test]
    fn a_held_key_repeats() {
        let held = KeyDown {
            repeat: true,
            ..down("ArrowDown", "ArrowDown")
        };
        let event = key_event(&held).unwrap();
        assert_eq!(event.kind, KeyEventKind::Repeat);
        assert_eq!(event.code, KeyCode::Down);
    }

    #[test]
    fn the_reload_button_keeps_enter_and_space_and_lets_go_on_escape() {
        let key = |key| reload_button_key(key, false, false, false);
        assert_eq!(key("Enter"), ReloadButtonKey::Activate);
        assert_eq!(key(" "), ReloadButtonKey::Activate);
        assert_eq!(key("Escape"), ReloadButtonKey::Blur);
        assert_eq!(key("Esc"), ReloadButtonKey::Blur);
        // Anything else is the page's as usual: Tab moves on, letters go to the app.
        for other in ["Tab", "a", "ArrowDown", "F1", "Backspace"] {
            assert_eq!(key(other), ReloadButtonKey::Pass, "{other}");
        }
        // With Ctrl, Alt or Meta it is a chord, not a press of the button.
        for (ctrl, alt, meta) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            for named in ["Enter", " ", "Escape"] {
                assert_eq!(
                    reload_button_key(named, ctrl, alt, meta),
                    ReloadButtonKey::Pass
                );
            }
        }
    }
}
