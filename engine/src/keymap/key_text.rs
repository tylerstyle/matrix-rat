//! A key as text: read from the config and from what is pressed in the key-bindings editor,
//! written to the config, and shown in the help. Which keys cannot be bound is decided here too.

use super::Context;
use super::defaults::{ALT, CTRL, SHIFT};
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use KeyCode::Char;

/// Makes equivalent key events compare equal: letters with Ctrl/Alt ignore case and
/// Shift, symbols typed with Shift (like `?`) ignore Shift, Shift-Tab is BackTab.
pub fn normalize(key: KeyEvent) -> (KeyCode, KeyModifiers) {
    let mut mods = key.modifiers & (CTRL | ALT | SHIFT);
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "input events stand in for the terminal's (crate::input)"
    )]
    let code = match key.code {
        Char(c) => {
            mods -= SHIFT;
            if mods.is_empty() {
                Char(c)
            } else {
                Char(c.to_ascii_lowercase())
            }
        }
        KeyCode::BackTab => {
            mods -= SHIFT;
            KeyCode::BackTab
        }
        KeyCode::Tab if mods.contains(SHIFT) => {
            mods -= SHIFT;
            KeyCode::BackTab
        }
        other => other,
    };
    (code, mods)
}

/// Validates that `(code, mods)` is representable cleanly in terminal input and allowed in `context`.
pub fn validate_binding(context: Context, code: KeyCode, mods: KeyModifiers) -> Result<(), String> {
    if mods == CTRL {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "input events stand in for the terminal's (crate::input)"
        )]
        match code {
            Char('i') => return Err("Ctrl-I collides with Tab in terminal input".to_owned()),
            Char('m') => return Err("Ctrl-M collides with Enter in terminal input".to_owned()),
            Char('[') => return Err("Ctrl-[ collides with Esc in terminal input".to_owned()),
            Char('c') => return Err("Ctrl-C is reserved to clear the draft".to_owned()),
            _ => {}
        }
    }
    if context == Context::Composer && mods.is_empty() && matches!(code, Char(_)) {
        return Err("plain characters always type in the Composer".to_owned());
    }
    Ok(())
}

/// What follows `name` and a dash at the start of `spec` (in any case), if a key follows.
/// Not by slicing at the modifier's length: in `"alt-ü"` the fifth byte, where `"ctrl-"`
/// would end, lies inside the `ü`.
fn after_modifier<'a>(spec: &'a str, name: &str) -> Option<&'a str> {
    let head = spec.get(..name.len())?;
    let rest = spec.get(name.len()..)?.strip_prefix('-')?;
    (head.eq_ignore_ascii_case(name) && !rest.is_empty()).then_some(rest)
}

/// Parses a key spec such as `"ctrl-q"`, `"alt-left"`, `"shift-enter"`, `"f5"`, or `"R"`.
pub fn parse_key(context: Context, spec: &str) -> Result<(KeyCode, KeyModifiers), String> {
    let mut rest = spec.trim();
    if rest.is_empty() {
        return Err("empty key binding".to_owned());
    }
    let mut mods = KeyModifiers::NONE;
    loop {
        let matched = [(CTRL, "ctrl"), (ALT, "alt"), (SHIFT, "shift")]
            .into_iter()
            .find_map(|(flag, name)| Some((flag, name, after_modifier(rest, name)?)));
        let Some((flag, name, after)) = matched else {
            break;
        };
        if mods.contains(flag) {
            return Err(format!("duplicate modifier \"{name}\" in \"{spec}\""));
        }
        mods |= flag;
        rest = after;
    }
    if rest.is_empty() {
        return Err(format!("missing key name in \"{spec}\""));
    }

    let raw_code = match rest.to_ascii_lowercase().as_str() {
        "enter" | "return" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "space" => Char(' '),
        "backspace" | "bs" => KeyCode::Backspace,
        "del" | "delete" => KeyCode::Delete,
        "ins" | "insert" => KeyCode::Insert,
        "menu" => KeyCode::Menu,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pgup" | "pageup" | "page_up" | "page-up" => KeyCode::PageUp,
        "pgdn" | "pagedown" | "page_down" | "page-down" => KeyCode::PageDown,
        "up" | "↑" => KeyCode::Up,
        "down" | "↓" => KeyCode::Down,
        "left" | "←" => KeyCode::Left,
        "right" | "→" => KeyCode::Right,
        other
            if other
                .strip_prefix('f')
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) =>
        {
            let n: u8 = other
                .strip_prefix('f')
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| format!("invalid function key \"{rest}\""))?;
            if !(1..=12).contains(&n) {
                return Err(format!("function key F{n} out of supported range F1..F12"));
            }
            KeyCode::F(n)
        }
        _ => {
            let mut chars = rest.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if !c.is_control() => Char(c),
                _ => {
                    return Err(format!(
                        "unknown key \"{rest}\" (supported modifiers: ctrl-, alt-, shift-)"
                    ));
                }
            }
        }
    };

    if matches!(raw_code, Char(_)) && mods.contains(SHIFT) {
        if mods.intersects(CTRL | ALT) {
            return Err(format!(
                "\"{spec}\" combines Shift with Ctrl/Alt on a character, which terminals fold together; omit shift-"
            ));
        }
        return Err(format!(
            "\"{spec}\" uses shift- on a character; write the shifted character directly (for example \"R\")"
        ));
    }

    let (code, norm_mods) = normalize(KeyEvent::new(raw_code, mods));
    validate_binding(context, code, norm_mods)?;
    Ok((code, norm_mods))
}

/// Validates a live key event from the interactive capture mode.
pub fn from_key_event(context: Context, key: KeyEvent) -> Result<(KeyCode, KeyModifiers), String> {
    let raw_mods = key.modifiers & (CTRL | ALT | SHIFT);
    if matches!(key.code, Char(_)) && raw_mods.contains(SHIFT) && raw_mods.intersects(CTRL | ALT) {
        return Err(
            "Ctrl/Alt+Shift with a letter cannot be distinguished reliably from Ctrl/Alt in terminal input"
                .to_owned(),
        );
    }
    if matches!(key.code, Char(c) if c.is_control()) {
        return Err("control character cannot be bound".to_owned());
    }
    let (code, mods) = normalize(key);
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "input events stand in for the terminal's (crate::input)"
    )]
    match code {
        Char(_)
        | KeyCode::Enter
        | KeyCode::Esc
        | KeyCode::Tab
        | KeyCode::BackTab
        | KeyCode::Backspace
        | KeyCode::Delete
        | KeyCode::Insert
        | KeyCode::Home
        | KeyCode::End
        | KeyCode::PageUp
        | KeyCode::PageDown
        | KeyCode::Up
        | KeyCode::Down
        | KeyCode::Left
        | KeyCode::Right
        | KeyCode::Menu
        | KeyCode::F(1..=12) => {}
        _ => return Err("unsupported key for key bindings".to_owned()),
    }
    validate_binding(context, code, mods)?;
    Ok((code, mods))
}

/// Formats `(code, mods)` for display in the help overlay, status bar, palette, and editor.
pub fn format_label(code: KeyCode, mods: KeyModifiers) -> String {
    let mut out = String::new();
    if mods.contains(CTRL) {
        out.push_str("Ctrl-");
    }
    if mods.contains(ALT) {
        out.push_str("Alt-");
    }
    if mods.contains(SHIFT) && code != KeyCode::BackTab {
        out.push_str("Shift-");
    }
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "input events stand in for the terminal's (crate::input)"
    )]
    match code {
        KeyCode::Enter => out.push_str("Enter"),
        KeyCode::Esc => out.push_str("Esc"),
        KeyCode::Tab => out.push_str("Tab"),
        KeyCode::BackTab => out.push_str("Shift-Tab"),
        KeyCode::Backspace => out.push_str("Backspace"),
        KeyCode::Delete => out.push_str("Del"),
        KeyCode::Insert => out.push_str("Ins"),
        KeyCode::Menu => out.push_str("Menu"),
        KeyCode::Home => out.push_str("Home"),
        KeyCode::End => out.push_str("End"),
        KeyCode::PageUp => out.push_str("PgUp"),
        KeyCode::PageDown => out.push_str("PgDn"),
        KeyCode::Up => out.push('↑'),
        KeyCode::Down => out.push('↓'),
        KeyCode::Left => out.push('←'),
        KeyCode::Right => out.push('→'),
        KeyCode::F(n) => out.push_str(&format!("F{n}")),
        Char(' ') => out.push_str("Space"),
        Char(c) => {
            if mods.is_empty() {
                out.push(c);
            } else {
                out.push(c.to_ascii_uppercase());
            }
        }
        other => out.push_str(&format!("{other:?}")),
    }
    out
}

/// Formats `(code, mods)` in canonical `config.toml` syntax that round-trips through `parse_key`.
pub fn format_config_key(code: KeyCode, mods: KeyModifiers) -> String {
    let mut out = String::new();
    if mods.contains(CTRL) {
        out.push_str("ctrl-");
    }
    if mods.contains(ALT) {
        out.push_str("alt-");
    }
    if mods.contains(SHIFT) && code != KeyCode::BackTab {
        out.push_str("shift-");
    }
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "input events stand in for the terminal's (crate::input)"
    )]
    match code {
        KeyCode::Enter => out.push_str("enter"),
        KeyCode::Esc => out.push_str("esc"),
        KeyCode::Tab => out.push_str("tab"),
        KeyCode::BackTab => out.push_str("backtab"),
        KeyCode::Backspace => out.push_str("backspace"),
        KeyCode::Delete => out.push_str("del"),
        KeyCode::Insert => out.push_str("ins"),
        KeyCode::Menu => out.push_str("menu"),
        KeyCode::Home => out.push_str("home"),
        KeyCode::End => out.push_str("end"),
        KeyCode::PageUp => out.push_str("pgup"),
        KeyCode::PageDown => out.push_str("pgdn"),
        KeyCode::Up => out.push_str("up"),
        KeyCode::Down => out.push_str("down"),
        KeyCode::Left => out.push_str("left"),
        KeyCode::Right => out.push_str("right"),
        KeyCode::F(n) => out.push_str(&format!("f{n}")),
        Char(' ') => out.push_str("space"),
        Char(c) => {
            if mods.is_empty() {
                out.push(c);
            } else {
                out.push(c.to_ascii_lowercase());
            }
        }
        other => out.push_str(&format!("{other:?}").to_ascii_lowercase()),
    }
    out
}

#[cfg(test)]
mod tests;
