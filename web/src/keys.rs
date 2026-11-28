//! The keyboard: a `keydown` event, field by field, into the engine's key
//! (docs/WEB-PHASE-2.md §2, "Keys and mouse"), as a terminal would have sent it.
//!
//! What a desktop needs for the demo (step 10). Step 13 completes it; the rule for which
//! chords stay the browser's ([`browser_keeps`]) is a fixed list here, until the shell can
//! ask the engine whether it binds a key to an action the browser shows.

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

/// The engine's key for a `keydown`, or `None` where the key is not the app's: the
/// browser does what it does with it, and the shell leaves the event alone. For every
/// key that goes to the app the shell stops the browser's own action (Tab moving the
/// focus, Space scrolling, Alt opening a menu).
///
/// - Input methods (`Dead`, `Process`, `keyCode` 229, `isComposing`) are skipped: they go
///   through the text field (step 15).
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
    let composing = down.composing || down.key_code == 229;
    // Step 13: macOS's Option-E, -U, -N and -I send `key` "Dead" with `altKey` (the
    // accent they start): with Alt and no AltGr or composition they are Alt-E and so on.
    if composing || matches!(down.key, "Dead" | "Process" | "Unidentified" | "") {
        return None;
    }
    if down.meta || browser_keeps(down) {
        return None;
    }
    let (code, modifiers) = match single_char(down.key) {
        Some(typed) => char_key(down, typed),
        None => {
            let code = named(down.key)?;
            if code == KeyCode::Tab && down.shift {
                (KeyCode::BackTab, held(down))
            } else {
                (code, held(down))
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

/// The chords the browser keeps, which never reach the app: reload, the address bar,
/// zoom, the developer tools, full screen, switching tabs, paste, and the browser's other
/// Ctrl letters that the engine binds nothing to; and Ctrl-G, whose action (search
/// everywhere) the browser hides (§3), so it stays the browser's "find again". Ctrl-N and
/// Ctrl-W are the app's: Chrome keeps them anyway, Firefox gives them to the page.
///
/// A fixed list: §2's rule (the browser's own action stops only for what the engine
/// binds) needs the engine to say what it binds in the current screen, step 13's.
pub fn browser_keeps(down: &KeyDown) -> bool {
    if matches!(down.key, "F5" | "F11" | "F12") {
        return true;
    }
    if !down.ctrl || down.alt || down.alt_graph {
        return false;
    }
    let zoom = matches!(down.key, "+" | "=" | "-" | "_" | "0")
        || matches!(
            down.code,
            "Equal" | "Minus" | "Digit0" | "NumpadAdd" | "NumpadSubtract" | "Numpad0"
        );
    let tabs = matches!(down.key, "Tab" | "PageUp" | "PageDown");
    let letter = letter(down);
    let tools = down.shift && matches!(letter, Some('i' | 'j' | 'c' | 'k'));
    // Reload, the address bar, find again; paste (it must reach the page's `paste`
    // event, step 13); a new tab, a bookmark, the history, the downloads, open and save:
    // the engine binds none of these letters with Ctrl.
    let browser = matches!(
        letter,
        Some('r' | 'l' | 'g' | 'v' | 't' | 'd' | 'h' | 'j' | 'o' | 's')
    );
    zoom || tabs || tools || browser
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
    use super::*;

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
        for key in [
            "Shift", "Control", "Alt", "Meta", "AltGraph", "CapsLock", "NumLock",
        ] {
            assert_eq!(key_event(&down(key, key)), None, "{key}");
        }
        assert_eq!(key_event(&down("AudioVolumeUp", "AudioVolumeUp")), None);
    }

    #[test]
    fn the_browsers_own_chords_stay_the_browsers() {
        let ctrl = |key, code| KeyDown {
            ctrl: true,
            ..down(key, code)
        };
        let ctrl_shift = |key, code| KeyDown {
            shift: true,
            ..ctrl(key, code)
        };
        for kept in [
            down("F5", "F5"),
            down("F11", "F11"),
            down("F12", "F12"),
            ctrl("r", "KeyR"),
            ctrl_shift("R", "KeyR"),
            ctrl("l", "KeyL"),
            ctrl("g", "KeyG"),
            ctrl("+", "Equal"),
            ctrl("=", "Equal"),
            ctrl("-", "Minus"),
            ctrl("0", "Digit0"),
            ctrl("Tab", "Tab"),
            ctrl_shift("Tab", "Tab"),
            ctrl("PageDown", "PageDown"),
            ctrl_shift("I", "KeyI"),
            ctrl_shift("J", "KeyJ"),
            ctrl_shift("C", "KeyC"),
            ctrl_shift("K", "KeyK"),
        ] {
            assert!(browser_keeps(&kept), "{}", kept.key);
            assert_eq!(key_event(&kept), None, "{}", kept.key);
        }
        for paste in [ctrl("v", "KeyV"), ctrl_shift("V", "KeyV")] {
            assert_eq!(key_event(&paste), None);
        }
        // The app's: the palette, find, the room filter, new room, the line editor's.
        for app in ["p", "f", "k", "n", "w", "c", "u", "a", "e", "b", "q", "z"] {
            let chord = ctrl(app, "");
            assert!(!browser_keeps(&chord), "{app}");
            assert!(key_event(&chord).is_some(), "{app}");
        }
        assert!(key_event(&down("F1", "F1")).is_some());
        // The same letters with Alt are the app's (Alt-R: the room filter).
        let alt_r = KeyDown {
            alt: true,
            ..down("r", "KeyR")
        };
        assert!(!browser_keeps(&alt_r));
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
