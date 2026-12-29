use super::{format_config_key, format_label, from_key_event, parse_key};
use crate::action::Action;
use crate::input::KeyCode;
use crate::keymap::defaults::{ALT, CTRL, NONE, SHIFT};
use crate::keymap::tests::key;
use crate::keymap::{Context, DEFAULT, Keymap, VIM_EXTRA};
use Context::{Composer, Global, Sidebar, Timeline};
use KeyCode::Char;

#[test]
fn every_default_binding_uses_standard_label() {
    for b in DEFAULT {
        assert_eq!(format_label(b.code, b.mods), b.label.as_ref());
    }
    for b in VIM_EXTRA {
        assert_eq!(format_label(b.code, b.mods), b.label.as_ref());
    }
}

#[test]
fn parse_and_format_config_key_round_trip() {
    for binding in DEFAULT.iter().chain(VIM_EXTRA.iter()) {
        let text = format_config_key(binding.code, binding.mods);
        let parsed = parse_key(binding.context, &text)
            .unwrap_or_else(|e| panic!("failed on {text} ({:?}): {e}", binding.context));
        assert_eq!(parsed, (binding.code, binding.mods), "{text}");
    }
    assert_eq!(parse_key(Global, "ctrl--").unwrap(), (Char('-'), CTRL));
    assert_eq!(parse_key(Global, "-").unwrap(), (Char('-'), NONE));
    assert_eq!(parse_key(Global, "Ctrl-Q").unwrap(), (Char('q'), CTRL));
    assert_eq!(parse_key(Timeline, "R").unwrap(), (Char('R'), NONE));
    assert_eq!(parse_key(Timeline, "space").unwrap(), (Char(' '), NONE));
    assert_eq!(parse_key(Global, "F12").unwrap(), (KeyCode::F(12), NONE));
    assert_eq!(parse_key(Global, "pgup").unwrap(), (KeyCode::PageUp, NONE));
    assert_eq!(
        parse_key(Global, "page-down").unwrap(),
        (KeyCode::PageDown, NONE)
    );
    assert_eq!(
        parse_key(Global, "shift-enter").unwrap(),
        (KeyCode::Enter, SHIFT)
    );
    assert_eq!(
        parse_key(Global, "shift-tab").unwrap(),
        (KeyCode::BackTab, NONE)
    );
}

/// A modifier was told by slicing the spec at its length, which panicked (at every
/// start, from `[keys]`) where that length fell inside a letter of a German keyboard.
#[test]
fn keys_with_letters_beyond_ascii_parse_or_are_refused_without_a_panic() {
    assert_eq!(parse_key(Global, "alt-ü").unwrap(), (Char('ü'), ALT));
    assert_eq!(parse_key(Global, "ALT-é").unwrap(), (Char('é'), ALT));
    assert_eq!(parse_key(Global, "ctrl-ß").unwrap(), (Char('ß'), CTRL));
    assert_eq!(parse_key(Global, "ö").unwrap(), (Char('ö'), NONE));
    for bad in [
        "strg-ö",
        "shiftö",
        "ctrlü-q",
        "äöü",
        "f\u{0661}",
        "alt-",
        "alt",
    ] {
        assert!(parse_key(Global, bad).is_err(), "{bad}");
    }
}

/// The fuzz harness found `"ƹFƹ"` panicking on 1.7.0: five bytes, so the test for
/// `alt-` cut it after four, inside the second `ƹ`. Every spot of a modifier's name
/// gets a character of two, three and four bytes here, so no cut lands inside one.
#[test]
fn a_key_with_a_wide_character_where_a_modifier_ends_is_refused_without_a_panic() {
    assert!(parse_key(Global, "ƹFƹ").is_err());
    let mut specs = vec![
        "ƹ-a".to_owned(),
        "fƹ".to_owned(),
        "Fƹ1".to_owned(),
        "ctrl-ƹFƹ".to_owned(),
    ];
    for name in ["ctrl-", "alt-", "shift-"] {
        for at in 0..=name.len() {
            for wide in ['ƹ', '€', '𝄞'] {
                let (head, tail) = name.split_at(at);
                specs.push(format!("{head}{wide}{tail}a"));
                specs.push(format!("{head}{wide}"));
                specs.push(format!("{wide}{head}{wide}{tail}{wide}"));
            }
        }
    }
    for spec in &specs {
        // Some of these name a key and some do not; what counts is the answer.
        let _ = parse_key(Global, spec);
    }
}

#[test]
fn unrepresentable_and_disallowed_keys_are_rejected() {
    for bad in [
        "",
        "ctrl-",
        "ctrl-ctrl-q",
        "meta-q",
        "f0",
        "f13",
        "ctrl-i",
        "ctrl-m",
        "ctrl-[",
        "ctrl-c",
        "shift-r",
        "ctrl-shift-r",
        "alt-shift-q",
    ] {
        assert!(
            parse_key(Global, bad).is_err(),
            "{bad} should have been rejected"
        );
    }
    // Plain chars cannot be bound in Composer.
    assert!(parse_key(Composer, "e").is_err());
    assert!(parse_key(Composer, "R").is_err());
    assert!(parse_key(Composer, "space").is_err());
    assert!(parse_key(Composer, "shift-enter").is_ok());

    // Interactive Shift+R is fine, but Ctrl+Shift+R is rejected.
    assert_eq!(
        from_key_event(Timeline, key(Char('R'), SHIFT)).unwrap(),
        (Char('R'), NONE)
    );
    assert!(from_key_event(Global, key(Char('R'), CTRL | SHIFT)).is_err());
    assert!(from_key_event(Composer, key(Char('a'), NONE)).is_err());
    assert!(from_key_event(Global, key(Char('c'), CTRL)).is_err());
}

#[test]
fn normalization() {
    let km = Keymap::default();
    assert_eq!(km.lookup(Global, key(Char('Q'), CTRL)), Some(Action::Quit));
    assert_eq!(
        km.lookup(Global, key(Char('R'), ALT | SHIFT)),
        Some(Action::FocusRoomFilter)
    );
    assert_eq!(
        km.lookup(Sidebar, key(Char('?'), SHIFT)),
        Some(Action::ToggleHelp)
    );
    assert_eq!(
        km.lookup(Global, key(KeyCode::BackTab, SHIFT)),
        Some(Action::FocusPrev)
    );
    assert_eq!(
        km.lookup(Global, key(KeyCode::Tab, SHIFT)),
        Some(Action::FocusPrev)
    );
}
