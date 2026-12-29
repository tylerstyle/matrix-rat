use super::defaults::{NONE, SHIFT};
use super::*;
use Context::{Composer, Global, Sidebar, Timeline};
use std::collections::HashSet;

pub(super) fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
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
