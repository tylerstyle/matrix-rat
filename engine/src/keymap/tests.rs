use super::*;
use std::collections::HashSet;

fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, mods)
}

#[test]
fn labels_from_names_the_keys_that_work_where_the_focus_is() {
    let keymap = Keymap::default();
    // Those bound everywhere first, then the context's own.
    assert_eq!(
        keymap.labels_from(Context::Sidebar, Action::ToggleHelp),
        ["F1", "?"]
    );
    assert_eq!(
        keymap.labels_from(Context::Sidebar, Action::FocusRoomFilter),
        ["Alt-R", "Ctrl-K"]
    );
    assert_eq!(
        keymap.labels_from(Context::Sidebar, Action::SidebarOpen),
        ["Enter"]
    );
    assert_eq!(
        keymap.labels_from(Context::Global, Action::ToggleHelp),
        ["F1"]
    );
    // Bound in another context only: not from here.
    assert!(
        keymap
            .labels_from(Context::Sidebar, Action::Send)
            .is_empty()
    );
    // A key that the context uses for something else does not count.
    let cfg = Config::parse("[keys.sidebar]\nsidebar_open = \"f1\"\n").unwrap();
    let (keymap, _) = Keymap::from_config(&cfg);
    assert_eq!(
        keymap.labels_from(Context::Sidebar, Action::ToggleHelp),
        ["?"]
    );
    assert_eq!(
        keymap.labels_from(Context::Sidebar, Action::SidebarOpen),
        ["F1"]
    );
    // The vim preset's Esc in the composer goes to the messages: from there
    // Esc is not a key for stepping back.
    let cfg = Config::parse("preset = \"vim\"\n").unwrap();
    let (keymap, _) = Keymap::from_config(&cfg);
    assert!(
        keymap
            .labels_from(Context::Composer, Action::Back)
            .is_empty()
    );
    assert_eq!(keymap.labels_from(Context::Sidebar, Action::Back), ["Esc"]);
    // It can be given a key of its own there (as docs/KEYS.md says).
    let cfg = Config::parse("preset = \"vim\"\n[keys.composer]\nback = \"alt-q\"\n").unwrap();
    let (keymap, warnings) = Keymap::from_config(&cfg);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        keymap.labels_from(Context::Composer, Action::Back),
        ["Alt-Q"]
    );
}

#[test]
fn action_table_has_unique_names_and_complete_mapping() {
    let mut names = HashSet::new();
    for spec in ACTIONS {
        assert!(
            names.insert(spec.name),
            "duplicate action name {}",
            spec.name
        );
        let round = action_spec(spec.action).expect("spec exists");
        assert_eq!(round.name, spec.name);
        assert_eq!(
            action_by_name(spec.name).map(|s| s.action),
            Some(spec.action)
        );
    }
    assert_eq!(
        action_by_name("SETTINGS").map(|s| s.action),
        Some(Action::OpenSettings)
    );
    assert_eq!(action_by_name("unknown_action"), None);
}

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

/// Binding, unbinding or resetting an action that cannot have a key panicked
/// (`expect`); the editor never offers one, and now it changes nothing.
#[test]
fn an_action_that_cannot_have_a_key_changes_nothing_and_does_not_panic() {
    let mut keymap = Keymap::default();
    let before = keymap.bindings.clone();
    assert_eq!(
        keymap.apply_rebind(Global, Action::LoginSubmit, Char('x'), CTRL),
        None
    );
    assert!(keymap.unbind_action(Global, Action::LoginSubmit).is_err());
    assert!(keymap.reset_action(Global, Action::LoginSubmit).is_err());
    assert_eq!(keymap.bindings, before);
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
fn context_wins_over_global_and_falls_back() {
    let km = Keymap::default();
    assert_eq!(
        km.lookup(Composer, key(KeyCode::Enter, NONE)),
        Some(Action::Send)
    );
    assert_eq!(
        km.lookup(Timeline, key(KeyCode::Enter, NONE)),
        Some(Action::Reply)
    );
    assert_eq!(
        km.lookup(Composer, key(KeyCode::Enter, SHIFT)),
        Some(Action::Newline)
    );
    assert_eq!(
        km.lookup(Composer, key(KeyCode::Tab, NONE)),
        Some(Action::FocusNext)
    );
    assert_eq!(km.lookup(Composer, key(Char('e'), NONE)), None);
    assert_eq!(km.lookup(Composer, key(Char('?'), SHIFT)), None);
}

#[test]
fn composer_plain_chars_always_type_even_with_global_plain_binding() {
    let cfg = Config::parse("[keys.global]\nsettings = \"j\"\n").unwrap();
    let (km, warnings) = Keymap::from_config(&cfg);
    assert!(warnings.is_empty(), "{warnings:?}");
    // Triggering works in Timeline/Sidebar...
    assert_eq!(
        km.lookup(Timeline, key(Char('j'), NONE)),
        Some(Action::OpenSettings)
    );
    // ...but Composer MUST still let the user type 'j'.
    assert_eq!(km.lookup(Composer, key(Char('j'), NONE)), None);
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

#[test]
fn no_duplicate_bindings_within_a_context() {
    for base in [
        Keymap::from_preset(Preset::Default),
        Keymap::from_preset(Preset::Vim),
    ] {
        for (i, a) in base.bindings().iter().enumerate() {
            for b in &base.bindings()[i + 1..] {
                assert!(
                    !(a.context == b.context && a.code == b.code && a.mods == b.mods),
                    "{} bound twice in {:?} ({})",
                    a.label,
                    a.context,
                    base.preset().name()
                );
            }
        }
    }
}

#[test]
fn room_management_keys() {
    let km = Keymap::default();
    for context in [Global, Sidebar, Timeline, Composer] {
        assert_eq!(
            km.lookup(context, key(Char('n'), CTRL)),
            Some(Action::NewRoom)
        );
        assert_eq!(
            km.lookup(context, key(KeyCode::F(4), NONE)),
            Some(Action::RoomInfo)
        );
    }
    assert_eq!(
        km.lookup(Global, key(Char('N'), CTRL | SHIFT)),
        Some(Action::NewRoom)
    );
    assert_eq!(km.lookup(Composer, key(Char('n'), NONE)), None);
    assert_eq!(km.lookup(Global, key(KeyCode::F(4), CTRL)), None);
}

#[test]
fn a_key_the_user_bound_is_told_from_the_presets() {
    let alt = |c| key(Char(c), ALT);
    let own = |config: &str, c| {
        // (It warns that the preset's action loses the key.)
        let (km, _) = Keymap::from_config(&Config::parse(config).unwrap());
        km.is_own(Composer, alt(c))
    };
    // The preset's own shortcuts, and a key that does nothing.
    for c in ['e', 'u', 'n', 'i', 'z'] {
        assert!(!own("", c), "{c}");
    }
    // Another action on the key, and the same one given to the message box on purpose.
    assert!(own("[keys.global]\nsettings = \"alt-u\"", 'u'));
    assert!(!own("[keys.global]\nsettings = \"alt-u\"", 'e'));
    assert!(own("[keys.composer]\nemoji = \"alt-e\"", 'e'));
    // Written as the preset has it: nothing was changed.
    assert!(!own("[keys.global]\nemoji = \"alt-e\"", 'e'));
}

#[test]
fn config_overrides_conflicts_order_and_quit_rail() {
    let cfg = Config::parse(
        r#"
            [keys]
            help = "f6"

            [keys.global]
            settings = "f5"
            cycle_theme = []
            search = "none"
            quit = []

            [keys.timeline]
            zebra_typo = 123
            edit = "Q"
            reply = ["enter", "R"]
            open = "R"
            "#,
    )
    .unwrap();
    let (km, warnings) = Keymap::from_config(&cfg);
    assert_eq!(km.label_for(Action::ToggleHelp), Some("F6"));
    assert_eq!(
        km.lookup(Global, key(KeyCode::F(5), NONE)),
        Some(Action::OpenSettings)
    );
    assert_eq!(km.lookup(Global, key(KeyCode::F(2), NONE)), None);
    assert_eq!(km.label_for(Action::CycleTheme), None);
    assert_eq!(km.lookup(Global, key(Char('f'), CTRL)), None);
    // Quit rail restored Ctrl-Q after `quit = []` left Quit with zero bindings.
    assert_eq!(km.lookup(Global, key(Char('q'), CTRL)), Some(Action::Quit));
    // Within Timeline: `open = "R"` declared AFTER `reply = ["enter", "R"]` wins `R`,
    // while `reply` keeps `Enter`.
    assert_eq!(
        km.lookup(Timeline, key(KeyCode::Enter, NONE)),
        Some(Action::Reply)
    );
    assert_eq!(
        km.lookup(Timeline, key(Char('R'), NONE)),
        Some(Action::Open)
    );
    assert_eq!(
        km.lookup(Timeline, key(Char('Q'), NONE)),
        Some(Action::Edit)
    );
    assert!(
        warnings.iter().any(|w| w.contains("zebra_typo")),
        "{warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("Quit cannot be unbound")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("overrides 'reply'")),
        "{warnings:?}"
    );
}

#[test]
fn invalid_config_values_do_not_drop_valid_settings_or_keys() {
    let cfg = Config::parse(
        r#"
            theme = "nord"
            preset = "emacs"

            [keys]
            global = 42
            bad_action = "f5"
            settings = ["ctrl-c", "f8"]
            "#,
    )
    .unwrap();
    assert_eq!(cfg.theme, "nord");
    let (km, warnings) = Keymap::from_config(&cfg);
    assert_eq!(km.preset(), Preset::Default);
    assert_eq!(
        km.lookup(Global, key(KeyCode::F(8), NONE)),
        Some(Action::OpenSettings)
    );
    assert!(warnings.iter().any(|w| w.contains("emacs")), "{warnings:?}");
    assert!(
        warnings.iter().any(|w| w.contains("bad_action")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("Ctrl-C")),
        "{warnings:?}"
    );
}

#[test]
fn vim_preset_bindings_and_composer_precedence() {
    let cfg = Config::parse("[keys]\npreset = \"vim\"\n").unwrap();
    let (km, warnings) = Keymap::from_config(&cfg);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(km.preset(), Preset::Vim);

    assert_eq!(
        km.lookup(Sidebar, key(Char('j'), NONE)),
        Some(Action::SidebarDown)
    );
    assert_eq!(
        km.lookup(Sidebar, key(Char('k'), NONE)),
        Some(Action::SidebarUp)
    );
    assert_eq!(
        km.lookup(Sidebar, key(Char('g'), NONE)),
        Some(Action::SidebarTop)
    );
    assert_eq!(
        km.lookup(Sidebar, key(Char('G'), NONE)),
        Some(Action::SidebarBottom)
    );
    assert_eq!(
        km.lookup(Sidebar, key(Char('l'), NONE)),
        Some(Action::Focus(Pane::Timeline))
    );
    assert_eq!(
        km.lookup(Sidebar, key(Char('i'), NONE)),
        Some(Action::Focus(Pane::Composer))
    );
    assert_eq!(
        km.lookup(Sidebar, key(Char('/'), NONE)),
        Some(Action::Search)
    );

    assert_eq!(
        km.lookup(Timeline, key(Char('j'), NONE)),
        Some(Action::SelectNewer)
    );
    assert_eq!(
        km.lookup(Timeline, key(Char('k'), NONE)),
        Some(Action::SelectOlder)
    );
    assert_eq!(
        km.lookup(Timeline, key(Char('g'), NONE)),
        Some(Action::JumpToOldest)
    );
    assert_eq!(
        km.lookup(Timeline, key(Char('G'), NONE)),
        Some(Action::JumpToNewest)
    );
    assert_eq!(
        km.lookup(Timeline, key(Char('h'), NONE)),
        Some(Action::Focus(Pane::Sidebar))
    );
    assert_eq!(
        km.lookup(Timeline, key(Char('l'), NONE)),
        Some(Action::Focus(Pane::Composer))
    );
    assert_eq!(
        km.lookup(Timeline, key(Char('i'), NONE)),
        Some(Action::Focus(Pane::Composer))
    );
    assert_eq!(
        km.lookup(Timeline, key(Char('/'), NONE)),
        Some(Action::Search)
    );

    assert_eq!(
        km.lookup(Composer, key(KeyCode::Esc, NONE)),
        Some(Action::Focus(Pane::Timeline))
    );
    assert_eq!(km.lookup(Composer, key(Char('j'), NONE)), None);
    assert_eq!(km.lookup(Composer, key(Char('i'), NONE)), None);
    assert_eq!(km.lookup(Composer, key(Char('/'), NONE)), None);
    assert_eq!(km.lookup(Composer, key(Char('G'), NONE)), None);
}

#[test]
fn quit_override_in_another_context_keeps_quit_without_restoring_ctrl_q() {
    let cfg = Config::parse(
        r#"
            [keys.global]
            quit = []
            [keys.timeline]
            quit = "Q"
            "#,
    )
    .unwrap();
    let (km, warnings) = Keymap::from_config(&cfg);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(km.lookup(Global, key(Char('q'), CTRL)), None);
    assert_eq!(
        km.lookup(Timeline, key(Char('Q'), NONE)),
        Some(Action::Quit)
    );
}

#[test]
fn alt_l_plays_waiting_voice_note_in_every_preset_without_conflict() {
    for preset in Preset::ALL {
        let km = Keymap::from_preset(preset);
        assert_eq!(
            km.lookup(Composer, key(Char('l'), ALT)),
            Some(Action::PlayVoiceNote),
            "{preset:?}"
        );
        // Only one binding claims Alt-L in Composer (and none in Global).
        assert_eq!(
            km.bindings()
                .iter()
                .filter(|b| b.code == Char('l')
                    && b.mods == ALT
                    && matches!(b.context, Global | Composer))
                .count(),
            1,
            "{preset:?}"
        );
    }
}
