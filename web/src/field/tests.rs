use super::*;
use crate::keybar::{BarKey, LatchState};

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

#[test]
fn field_mode_parses_setting_and_respects_coarse_pointer() {
    assert_eq!(FieldMode::parse(None), FieldMode::Auto);
    assert_eq!(FieldMode::parse(Some("")), FieldMode::Auto);
    assert_eq!(FieldMode::parse(Some("auto")), FieldMode::Auto);
    assert_eq!(FieldMode::parse(Some(" ALWAYS ")), FieldMode::Always);
    assert_eq!(FieldMode::parse(Some("never")), FieldMode::Never);
    assert_eq!(FieldMode::parse(Some("bogus")), FieldMode::Auto);

    assert_eq!(
        FieldMode::Auto.presentation(false, false),
        FieldPresentation::Desktop
    );
    assert_eq!(
        FieldMode::Auto.presentation(false, true),
        FieldPresentation::Desktop
    );
    assert_eq!(
        FieldMode::Auto.presentation(true, true),
        FieldPresentation::Overlay
    );
    assert_eq!(
        FieldMode::Auto.presentation(true, false),
        FieldPresentation::Bar
    );
    assert_eq!(
        FieldMode::Always.presentation(false, false),
        FieldPresentation::Bar
    );
    assert_eq!(
        FieldMode::Always.presentation(true, true),
        FieldPresentation::Bar
    );
    assert_eq!(
        FieldMode::Never.presentation(false, false),
        FieldPresentation::Hidden
    );
    assert_eq!(
        FieldMode::Never.presentation(true, false),
        FieldPresentation::Hidden
    );
    assert_eq!(
        FieldMode::Never.presentation(true, true),
        FieldPresentation::Hidden
    );
    assert!(!FieldPresentation::Hidden.is_active());
    assert!(FieldPresentation::Overlay.is_active());
    assert!(FieldPresentation::Bar.is_active());
    assert!(FieldPresentation::Desktop.is_active());
    assert!(!FieldPresentation::Desktop.takes_layout_height());
    assert!(!FieldPresentation::Overlay.takes_layout_height());
    assert!(FieldPresentation::Bar.takes_layout_height());
}

#[test]
fn only_a_collapsed_selection_is_a_caret() {
    // Collapsed: at the start, in the middle, at the end.
    assert_eq!(collapsed_caret("aa\nbb", Some(0), Some(0)), Some(0));
    assert_eq!(collapsed_caret("aa\nbb", Some(2), Some(2)), Some(2));
    assert_eq!(collapsed_caret("aa\nbb", Some(5), Some(5)), Some(5));
    // A range (Android's long press selects a word) moves nothing.
    assert_eq!(collapsed_caret("aa\nbb", Some(0), Some(2)), None);
    assert_eq!(collapsed_caret("aa\nbb", Some(3), Some(5)), None);
    // UTF-16 units to bytes: the surrogate pair is two units and four bytes.
    assert_eq!(collapsed_caret("a🐀b", Some(3), Some(3)), Some(5));
    // Unknown bounds (a control without selection) are no caret.
    assert_eq!(collapsed_caret("aa", None, Some(1)), None);
    assert_eq!(collapsed_caret("aa", Some(1), None), None);
    assert_eq!(collapsed_caret("aa", None, None), None);
}

#[test]
fn field_selection_state_handles_ascii_emoji_collapsed_and_none() {
    assert_eq!(
        field_selection_state("hello world here", Some(6), Some(11)),
        Some(FieldSelection::Range(6, 11))
    );
    // Swapped bounds normalize cleanly.
    assert_eq!(
        field_selection_state("hello world here", Some(11), Some(6)),
        Some(FieldSelection::Range(6, 11))
    );
    // Multi-byte astral emoji: 😀 is 2 UTF-16 code units and 4 UTF-8 bytes.
    assert_eq!(
        field_selection_state("a😀b", Some(1), Some(3)),
        Some(FieldSelection::Range(1, 5))
    );
    assert_eq!(
        field_selection_state("a😀b", Some(3), Some(4)),
        Some(FieldSelection::Range(5, 6))
    );
    // Mid-surrogate bounds floor to the same grapheme -> collapsed caret.
    assert_eq!(
        field_selection_state("a😀b", Some(1), Some(2)),
        Some(FieldSelection::Caret(1))
    );
    // Collapsed carets and empty string.
    assert_eq!(
        field_selection_state("a😀b", Some(3), Some(3)),
        Some(FieldSelection::Caret(5))
    );
    assert_eq!(
        field_selection_state("", Some(0), Some(0)),
        Some(FieldSelection::Caret(0))
    );
    // Missing bounds return None.
    assert_eq!(field_selection_state("aa", None, Some(1)), None);
    assert_eq!(field_selection_state("aa", Some(1), None), None);
    assert_eq!(field_selection_state("aa", None, None), None);
}

#[test]
fn utf16_and_byte_caret_round_trip_on_grapheme_boundaries() {
    // ASCII
    assert_eq!(utf16_to_byte("hello", 0), 0);
    assert_eq!(utf16_to_byte("hello", 3), 3);
    assert_eq!(utf16_to_byte("hello", 99), 5);
    assert_eq!(byte_to_utf16("hello", 3), 3);
    assert_eq!(byte_to_utf16("hello", 99), 5);

    // Multi-byte BMP (ü = 2 UTF-8 bytes, 1 UTF-16 unit; 中 = 3 UTF-8 bytes, 1 UTF-16 unit)
    let bmp = "aü中b";
    assert_eq!(utf16_to_byte(bmp, 1), 1);
    assert_eq!(utf16_to_byte(bmp, 2), 3);
    assert_eq!(utf16_to_byte(bmp, 3), 6);
    assert_eq!(utf16_to_byte(bmp, 4), 7);
    assert_eq!(byte_to_utf16(bmp, 3), 2);
    assert_eq!(byte_to_utf16(bmp, 6), 3);
    // Mid-char byte offset floors cleanly instead of panicking.
    assert_eq!(byte_to_utf16(bmp, 2), 1);

    // Astral emoji: 😀 is 4 UTF-8 bytes and 2 UTF-16 code units (surrogate pair).
    let emoji = "a😀b";
    assert_eq!(utf16_to_byte(emoji, 1), 1);
    // Mid-surrogate offset (2) floors to start of 😀 (byte 1).
    assert_eq!(utf16_to_byte(emoji, 2), 1);
    assert_eq!(utf16_to_byte(emoji, 3), 5);
    assert_eq!(utf16_to_byte(emoji, 4), 6);
    assert_eq!(byte_to_utf16(emoji, 5), 3);

    // Combining mark: "e\u{0301}" is one grapheme (2 UTF-16 units, 3 UTF-8 bytes).
    let combined = "e\u{0301}x";
    assert_eq!(utf16_to_byte(combined, 1), 0); // floors inside grapheme
    assert_eq!(utf16_to_byte(combined, 2), 3);
    assert_eq!(byte_to_utf16(combined, 3), 2);

    // ZWJ family emoji: single grapheme cluster across multiple code points.
    let family = "x👨\u{200d}👩\u{200d}👧y";
    let family_end = family.len() - 1;
    // Mid-ZWJ UTF-16 offset floors to start of the grapheme (byte 1).
    assert_eq!(utf16_to_byte(family, 3), 1);
    assert_eq!(
        utf16_to_byte(family, byte_to_utf16(family, family_end)),
        family_end
    );
}

#[test]
fn attrs_map_composer_line_and_secrets_without_autofill_leaks() {
    let composer = attrs_for(TextKind::Composer, EnterHint::Send);
    assert_eq!(composer.element, FieldElement::TextArea);
    assert_eq!(composer.input_type, "");
    assert_eq!(composer.input_mode, "text");
    assert_eq!(composer.enter_key_hint, "enter");
    assert_eq!(composer.autocomplete, "off");
    assert_eq!(composer.autocapitalize, "sentences");
    assert_eq!(composer.autocorrect, "on");
    assert_eq!(composer.spellcheck, "true");
    assert!(!composer.suppress_password_managers);

    let url = attrs_for(TextKind::Line(LineKind::Url), EnterHint::Next);
    assert_eq!(url.element, FieldElement::LineInput);
    assert_eq!(url.input_type, "text");
    assert_eq!(url.input_mode, "url");
    assert_eq!(url.enter_key_hint, "next");
    assert_eq!(url.autocomplete, "off");
    assert_eq!(url.autocapitalize, "off");
    assert_eq!(url.autocorrect, "off");
    assert_eq!(url.spellcheck, "false");
    assert!(!url.suppress_password_managers);

    let search = attrs_for(TextKind::Line(LineKind::Search), EnterHint::Search);
    assert_eq!(search.element, FieldElement::LineInput);
    assert_eq!(search.input_type, "search");
    assert_eq!(search.input_mode, "search");
    assert_eq!(search.enter_key_hint, "search");
    assert_eq!(search.autocomplete, "off");
    assert_eq!(search.autocapitalize, "off");
    assert_eq!(search.autocorrect, "off");
    assert_eq!(search.spellcheck, "false");
    assert!(!search.suppress_password_managers);

    let username = attrs_for(TextKind::Line(LineKind::Username), EnterHint::Next);
    assert_eq!(username.element, FieldElement::LineInput);
    assert_eq!(username.input_type, "text");
    assert_eq!(username.input_mode, "text");
    assert_eq!(username.enter_key_hint, "next");
    assert_eq!(username.autocomplete, "username");
    assert_eq!(username.autocapitalize, "off");
    assert_eq!(username.autocorrect, "off");
    assert_eq!(username.spellcheck, "false");
    assert!(!username.suppress_password_managers);

    let prose = attrs_for(TextKind::Line(LineKind::Prose), EnterHint::Done);
    assert_eq!(prose.element, FieldElement::LineInput);
    assert_eq!(prose.input_type, "text");
    assert_eq!(prose.input_mode, "text");
    assert_eq!(prose.enter_key_hint, "done");
    assert_eq!(prose.autocomplete, "off");
    assert_eq!(prose.autocapitalize, "sentences");
    assert_eq!(prose.autocorrect, "on");
    assert_eq!(prose.spellcheck, "true");
    assert!(!prose.suppress_password_managers);

    // A keyboard corrects the last word at Enter, unseen: not in a name.
    let name = attrs_for(TextKind::Line(LineKind::Name), EnterHint::Done);
    assert_eq!(name.autocorrect, "off");
    assert_eq!(name.spellcheck, "false");
    assert_eq!(
        FieldAttrs {
            autocorrect: "on",
            spellcheck: "true",
            ..name
        },
        prose
    );

    let ident = attrs_for(TextKind::Line(LineKind::Identifier), EnterHint::Go);
    assert_eq!(ident.element, FieldElement::LineInput);
    assert_eq!(ident.input_type, "text");
    assert_eq!(ident.input_mode, "text");
    assert_eq!(ident.enter_key_hint, "go");
    assert_eq!(ident.autocomplete, "off");
    assert_eq!(ident.autocapitalize, "off");
    assert_eq!(ident.autocorrect, "off");
    assert_eq!(ident.spellcheck, "false");
    assert!(!ident.suppress_password_managers);

    let login_password = attrs_for(
        TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
        EnterHint::Go,
    );
    assert_eq!(login_password.element, FieldElement::SecretInput);
    assert_eq!(login_password.input_type, "password");
    assert_eq!(login_password.input_mode, "");
    assert_eq!(login_password.enter_key_hint, "go");
    assert_eq!(login_password.autocomplete, "current-password");
    assert_eq!(login_password.autocapitalize, "off");
    assert_eq!(login_password.autocorrect, "off");
    assert_eq!(login_password.spellcheck, "false");
    assert!(!login_password.suppress_password_managers);

    let oneoff_masked = attrs_for(
        TextKind::Secret {
            masked: true,
            kind: SecretKind::OneOffSecret,
        },
        EnterHint::Go,
    );
    assert_eq!(oneoff_masked.element, FieldElement::SecretInput);
    assert_eq!(oneoff_masked.input_type, "password");
    assert_eq!(oneoff_masked.input_mode, "");
    assert_eq!(oneoff_masked.autocomplete, "off");
    assert!(oneoff_masked.suppress_password_managers);

    let recovery = attrs_for(
        TextKind::Secret {
            masked: false,
            kind: SecretKind::OneOffSecret,
        },
        EnterHint::Go,
    );
    assert_eq!(recovery.element, FieldElement::ShownSecretInput);
    assert_eq!(recovery.input_type, "text");
    assert_eq!(recovery.input_mode, "");
    assert_eq!(recovery.autocomplete, "off");
    assert_eq!(recovery.autocorrect, "off");
    assert_eq!(recovery.spellcheck, "false");
    assert!(recovery.suppress_password_managers);
}

#[test]
fn a_secret_on_a_computer_is_a_password_field_unless_a_text_field_is_as_private() {
    let control = FieldElement::for_secret_on_a_computer;
    assert_eq!(control(false), FieldElement::SecretInput);
    assert_eq!(control(true), FieldElement::ShownSecretInput);
}

#[test]
fn mount_transition_enforces_single_mounted_control_and_secret_wipe() {
    let all = [
        None,
        Some(FieldElement::TextArea),
        Some(FieldElement::LineInput),
        Some(FieldElement::SecretInput),
        Some(FieldElement::ShownSecretInput),
    ];
    for prev in all {
        for next in all {
            let plan = mount_transition(prev, next);
            if prev == next {
                assert_eq!(plan.attach, None);
                assert!(!plan.detach_textarea);
                assert!(!plan.detach_line);
                assert_eq!(plan.leave_secret, None);
                continue;
            }
            assert_eq!(plan.attach, next);
            assert_eq!(plan.detach_textarea, prev == Some(FieldElement::TextArea));
            assert_eq!(plan.detach_line, prev == Some(FieldElement::LineInput));
            assert_eq!(plan.leave_secret, prev.filter(|p| p.is_secret()));
        }
    }
}

/// A browser offers to save what is typed into an element that was a password field
/// once, so a control either always is one or never.
#[test]
fn a_control_is_always_or_never_a_password_field() {
    for kind in [SecretKind::LoginPassword, SecretKind::OneOffSecret] {
        for masked in [true, false] {
            let attrs = attrs_for(TextKind::Secret { masked, kind }, EnterHint::Go);
            assert!(attrs.element.is_secret());
            assert_eq!(
                attrs.element == FieldElement::SecretInput,
                attrs.input_type == "password",
                "{kind:?}, masked {masked}"
            );
        }
    }
    for kind in [
        LineKind::Url,
        LineKind::Search,
        LineKind::Username,
        LineKind::Prose,
        LineKind::Name,
        LineKind::Identifier,
    ] {
        let attrs = attrs_for(TextKind::Line(kind), EnterHint::Go);
        assert!(!attrs.element.is_secret());
        assert_ne!(attrs.input_type, "password", "{kind:?}");
    }
}

#[test]
fn slash_command_draft_disables_autocorrect_and_restores_after() {
    for plain in ["", "hello", "hello /goto", "//literal slash", "  //escaped"] {
        assert!(!is_slash_command_draft(plain), "plain={plain:?}");
        let attrs = attrs_for_phone_text(TextKind::Composer, EnterHint::Send, false, plain);
        assert_eq!(attrs.autocorrect, "on", "plain={plain:?}");
        assert_eq!(attrs.spellcheck, "true", "plain={plain:?}");
        assert_eq!(attrs.autocapitalize, "sentences", "plain={plain:?}");
        assert_eq!(attrs.enter_key_hint, "enter");
    }
    for cmd in ["/", "/goto", "/goto 2026-11-30", "  /topic new"] {
        assert!(is_slash_command_draft(cmd), "cmd={cmd:?}");
        let attrs = attrs_for_phone_text(TextKind::Composer, EnterHint::Send, false, cmd);
        assert_eq!(attrs.autocorrect, "off", "cmd={cmd:?}");
        assert_eq!(attrs.spellcheck, "false", "cmd={cmd:?}");
        assert_eq!(attrs.autocapitalize, "off", "cmd={cmd:?}");
        assert_eq!(attrs.enter_key_hint, "enter");

        let attrs_send = attrs_for_phone_text(TextKind::Composer, EnterHint::Send, true, cmd);
        assert_eq!(attrs_send.autocorrect, "off");
        assert_eq!(attrs_send.spellcheck, "false");
        assert_eq!(attrs_send.autocapitalize, "off");
        assert_eq!(attrs_send.enter_key_hint, "send");
    }
    // Prose line fields stay on even if text starts with "/".
    let prose = attrs_for_phone_text(
        TextKind::Line(LineKind::Prose),
        EnterHint::Done,
        false,
        "/topic",
    );
    assert_eq!(prose.autocorrect, "on");
    assert_eq!(prose.spellcheck, "true");
    assert_eq!(prose.autocapitalize, "sentences");
    // Identifier, search, URL, username, and secret fields stay off regardless of text.
    for kind in [
        TextKind::Line(LineKind::Url),
        TextKind::Line(LineKind::Search),
        TextKind::Line(LineKind::Username),
        TextKind::Line(LineKind::Identifier),
        TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
        TextKind::Secret {
            masked: false,
            kind: SecretKind::OneOffSecret,
        },
    ] {
        let attrs = attrs_for_phone_text(kind, EnterHint::Go, false, "plain");
        assert_eq!(attrs.autocorrect, "off");
        assert_eq!(attrs.spellcheck, "false");
        assert_eq!(attrs.autocapitalize, "off");
    }
}

#[test]
fn route_field_key_splits_native_editing_from_engine_actions() {
    let mut latch = ModifierLatch::default();
    let mut hw = HardwareKeyboard::default();
    let composer = TextKind::Composer;
    let line = TextKind::Line(LineKind::Search);

    // Plain typing, navigation, and deletions stay native in the field (fine pointer).
    for ev in [
        down("a", "KeyA"),
        down(" ", "Space"),
        down("Backspace", "Backspace"),
        down("Delete", "Delete"),
        down("ArrowLeft", "ArrowLeft"),
        down("ArrowRight", "ArrowRight"),
        down("Home", "Home"),
        down("End", "End"),
    ] {
        assert_eq!(
            route_field_key(&ev, &mut latch, composer, false, false, false, &mut hw),
            FieldKeyAction::Native,
            "{}",
            ev.key
        );
    }

    // Platform editing chords stay native.
    for ev in [
        KeyDown {
            ctrl: true,
            ..down("c", "KeyC")
        },
        KeyDown {
            ctrl: true,
            ..down("x", "KeyX")
        },
        KeyDown {
            ctrl: true,
            ..down("v", "KeyV")
        },
        KeyDown {
            ctrl: true,
            ..down("a", "KeyA")
        },
        KeyDown {
            ctrl: true,
            ..down("z", "KeyZ")
        },
        KeyDown {
            ctrl: true,
            ..down("ArrowLeft", "ArrowLeft")
        },
        KeyDown {
            ctrl: true,
            ..down("Backspace", "Backspace")
        },
        KeyDown {
            alt: true,
            ..down("Backspace", "Backspace")
        },
        KeyDown {
            shift: true,
            ..down("Insert", "Insert")
        },
        KeyDown {
            meta: true,
            ..down("v", "KeyV")
        },
    ] {
        assert_eq!(
            route_field_key(&ev, &mut latch, composer, false, false, false, &mut hw),
            FieldKeyAction::Native,
            "{}",
            ev.key
        );
    }

    // Fine pointer: Enter while composing stays native; hardware Enter
    // (code="Enter"/"NumpadEnter") routes to the engine even without prior typing;
    // soft-keyboard Enter (empty code) stays native in Composer while submitting
    // in Line/Secret fields.
    let mut fresh_hw = HardwareKeyboard::default();
    assert_eq!(
        route_field_key(
            &down("Enter", "Enter"),
            &mut latch,
            composer,
            true,
            false,
            false,
            &mut fresh_hw
        ),
        FieldKeyAction::Native
    );
    assert_eq!(
        route_field_key(
            &down("Enter", "Enter"),
            &mut latch,
            composer,
            false,
            false,
            false,
            &mut fresh_hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );
    assert_eq!(
        route_field_key(
            &down("Enter", "NumpadEnter"),
            &mut latch,
            composer,
            false,
            false,
            false,
            &mut fresh_hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );
    assert_eq!(
        route_field_key(
            &down("Enter", ""),
            &mut latch,
            composer,
            false,
            false,
            false,
            &mut fresh_hw
        ),
        FieldKeyAction::Native
    );
    assert_eq!(
        route_field_key(
            &down("Enter", ""),
            &mut latch,
            line,
            false,
            false,
            false,
            &mut fresh_hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );
    assert_eq!(
        route_field_key(
            &down("Enter", ""),
            &mut latch,
            TextKind::Secret {
                masked: true,
                kind: SecretKind::LoginPassword,
            },
            false,
            false,
            false,
            &mut fresh_hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );
    // Shift-Enter keeps SHIFT in Composer (newline), collapses to plain Enter in Line.
    let shift_enter = KeyDown {
        shift: true,
        ..down("Enter", "Enter")
    };
    assert_eq!(
        route_field_key(
            &shift_enter,
            &mut latch,
            composer,
            false,
            false,
            false,
            &mut fresh_hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, SHIFT))
    );
    assert_eq!(
        route_field_key(
            &shift_enter,
            &mut latch,
            line,
            false,
            false,
            false,
            &mut fresh_hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );

    // Esc, Tab, Shift-Tab, Up, Down, PageUp, PageDown, F-keys, and app Ctrl/Alt chords
    // route to the engine.
    assert_eq!(
        route_field_key(
            &down("Escape", "Escape"),
            &mut latch,
            composer,
            false,
            false,
            false,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Esc, NONE))
    );
    assert_eq!(
        route_field_key(
            &down("Tab", "Tab"),
            &mut latch,
            composer,
            false,
            false,
            false,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Tab, NONE))
    );
    assert_eq!(
        route_field_key(
            &KeyDown {
                shift: true,
                ..down("Tab", "Tab")
            },
            &mut latch,
            composer,
            false,
            false,
            false,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::BackTab, SHIFT))
    );
    assert_eq!(
        route_field_key(
            &down("ArrowUp", "ArrowUp"),
            &mut latch,
            composer,
            false,
            false,
            false,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Up, NONE))
    );
    assert_eq!(
        route_field_key(
            &KeyDown {
                ctrl: true,
                ..down("p", "KeyP")
            },
            &mut latch,
            composer,
            false,
            false,
            false,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Char('p'), CTRL))
    );
    assert_eq!(
        route_field_key(
            &KeyDown {
                alt: true,
                ..down("ArrowLeft", "ArrowLeft")
            },
            &mut latch,
            composer,
            false,
            false,
            false,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Left, ALT))
    );

    // Key-bar latch: Android Unidentified / keyCode 229 leaves latch intact for beforeinput,
    // while a real keydown 'p' consumes the latch and goes to the engine.
    latch.press_bar(BarKey::Ctrl);
    assert_eq!(
        route_field_key(
            &KeyDown {
                key_code: 229,
                ..down("Unidentified", "")
            },
            &mut latch,
            composer,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Native
    );
    assert_eq!(latch.ctrl, LatchState::Latched);
    assert_eq!(
        route_field_key(
            &down("p", "KeyP"),
            &mut latch,
            composer,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Char('p'), CTRL))
    );
    assert_eq!(latch.ctrl, LatchState::Off);
}

#[test]
fn coarse_pointer_gboard_enter_inserts_newline_until_hardware_keyboard_seen() {
    let mut latch = ModifierLatch::default();
    let mut hw = HardwareKeyboard::default();
    let composer = TextKind::Composer;
    let line = TextKind::Line(LineKind::Search);
    let secret = TextKind::Secret {
        masked: true,
        kind: SecretKind::LoginPassword,
    };

    let gboard_letter = KeyDown {
        key_code: 229,
        ..down("Unidentified", "")
    };
    let gboard_enter = KeyDown {
        key_code: 13,
        ..down("Enter", "Enter")
    };

    // Soft-keyboard letters (Unidentified / 229) and non-printable keys do not mark
    // a hardware keyboard as seen, so Gboard's Enter (code="Enter", keyCode=13)
    // stays Native in Composer (inserting a new line instead of sending).
    assert_eq!(
        route_field_key(
            &gboard_letter,
            &mut latch,
            composer,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Native
    );
    assert_eq!(
        route_field_key(
            &down("Backspace", "Backspace"),
            &mut latch,
            composer,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Native
    );
    assert!(!hw.seen());
    assert_eq!(
        route_field_key(
            &gboard_enter,
            &mut latch,
            composer,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Native
    );
    assert!(!hw.seen());

    // Single-line and secret fields still submit on Enter on a coarse pointer, and
    // typing a raw Android digit in a one-line field (e.g. Homeserver port `:443`)
    // never flips composer Enter to Send.
    let raw_digit = KeyDown {
        key_code: 52,
        ..down("4", "Digit4")
    };
    assert_eq!(
        route_field_key(&raw_digit, &mut latch, line, false, true, false, &mut hw),
        FieldKeyAction::Native
    );
    assert_eq!(
        route_field_key(&raw_digit, &mut latch, secret, false, true, false, &mut hw),
        FieldKeyAction::Native
    );
    assert!(!hw.seen(), "line/secret digits must not mark hardware seen");
    assert_eq!(
        route_field_key(
            &gboard_enter,
            &mut latch,
            composer,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Native
    );
    assert_eq!(
        route_field_key(&gboard_enter, &mut latch, line, false, true, false, &mut hw),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );
    assert_eq!(
        route_field_key(
            &gboard_enter,
            &mut latch,
            secret,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );

    // While a completion popup is open in the composer, plain Enter goes to the
    // engine to accept the completion even on a coarse pointer with soft keyboard open.
    assert_eq!(
        route_field_key(
            &gboard_enter,
            &mut latch,
            composer,
            false,
            true,
            true,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );
    assert!(!hw.seen());

    // Ctrl-modified or Alt-modified printable keys do NOT mark a hardware keyboard
    // (except AltGraph printable characters), and neither does a latched key-bar press.
    assert_eq!(
        route_field_key(
            &KeyDown {
                ctrl: true,
                ..down("p", "KeyP")
            },
            &mut latch,
            composer,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Char('p'), CTRL))
    );
    assert!(!hw.seen());
    latch.press_bar(BarKey::Ctrl);
    assert_eq!(
        route_field_key(
            &down("p", "KeyP"),
            &mut latch,
            composer,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Char('p'), CTRL))
    );
    assert_eq!(latch.ctrl, LatchState::Off);
    assert!(
        !hw.seen(),
        "latched key-bar press must not mark hardware seen"
    );

    // Item 3: when the soft keyboard is visibly open (`visualViewport` shrunk),
    // even a raw digit sent via Android `sendKeyChar` in the composer keeps
    // `hardware = seen && !soft_open == false`, so Enter STILL inserts a new line.
    hw.observe_viewport(390.0, 844.0, 1.0);
    hw.observe_viewport(390.0, 446.0, 1.0);
    assert_eq!(
        route_field_key(
            &raw_digit, &mut latch, composer, false, true, false, &mut hw
        ),
        FieldKeyAction::Native
    );
    assert!(!hw.is_active(), "soft keyboard open overrides seen");
    assert_eq!(
        route_field_key(
            &gboard_enter,
            &mut latch,
            composer,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Native
    );

    // Once the soft keyboard closes (viewport returns to full height), a real
    // printable letter in the composer activates hardware Enter -> sends.
    hw.observe_viewport(390.0, 844.0, 1.0);
    let hw_letter = KeyDown {
        key_code: 65,
        ..down("a", "KeyA")
    };
    assert_eq!(
        route_field_key(
            &hw_letter, &mut latch, composer, false, true, false, &mut hw
        ),
        FieldKeyAction::Native
    );
    assert!(hw.is_active());
    assert_eq!(
        route_field_key(
            &gboard_enter,
            &mut latch,
            composer,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );

    // Soft keyboard re-opening (visualViewport shrinks by >= 120 px after being
    // full height) resets the hardware-keyboard flag so Return inserts a newline again.
    hw.observe_viewport(390.0, 446.0, 1.0);
    assert!(!hw.seen(), "soft-keyboard shrink resets hardware keyboard");
    assert!(!hw.is_active());
    assert_eq!(
        route_field_key(
            &gboard_enter,
            &mut latch,
            composer,
            false,
            true,
            false,
            &mut hw
        ),
        FieldKeyAction::Native
    );

    // Pinch-zoom (scale != 1.0) and orientation change (width changes) do not
    // spuriously reset a freshly observed hardware keyboard.
    hw.observe_viewport(390.0, 844.0, 1.0);
    hw.observe_field_keydown(&hw_letter);
    assert!(hw.is_active());
    hw.observe_viewport(390.0, 300.0, 1.5);
    assert!(hw.is_active(), "pinch-zoom must not reset active");
    hw.observe_viewport(844.0, 390.0, 1.0);
    assert!(hw.is_active(), "orientation change must not reset active");
    // Staying shrunk at the new orientation does not re-trigger, only a new shrink.
    hw.observe_viewport(844.0, 220.0, 1.0);
    assert!(
        !hw.is_active(),
        "new soft-keyboard shrink in landscape resets hardware keyboard"
    );
}

#[test]
fn beforeinput_joins_latch_and_mobile_soft_enter() {
    let mut latch = ModifierLatch::default();
    let composer = TextKind::Composer;
    let line = TextKind::Line(LineKind::Search);
    let secret = TextKind::Secret {
        masked: true,
        kind: SecretKind::LoginPassword,
    };

    // Normal text insertion passes through.
    assert_eq!(
        beforeinput_action("insertText", Some("h"), &mut latch, composer, false, false),
        BeforeInputAction::Allow
    );

    // Armed Ctrl latch intercepts soft-keyboard "P" (including auto-capitalized),
    // returns Ctrl-P, and clears the one-shot latch.
    latch.press_bar(BarKey::Ctrl);
    assert_eq!(
        beforeinput_action("insertText", Some("P"), &mut latch, composer, false, false),
        BeforeInputAction::Key(KeyEvent::new(KeyCode::Char('p'), CTRL))
    );
    assert_eq!(latch.ctrl, LatchState::Off);

    // Also works for Android Gboard `insertCompositionText` with latched Alt.
    latch.press_bar(BarKey::Alt);
    assert_eq!(
        beforeinput_action(
            "insertCompositionText",
            Some("e"),
            &mut latch,
            composer,
            true,
            false
        ),
        BeforeInputAction::Key(KeyEvent::new(KeyCode::Char('e'), ALT))
    );
    assert_eq!(latch.alt, LatchState::Off);

    // In the Composer without completion open, soft-keyboard Enter (`insertLineBreak` /
    // `insertParagraph` / `"\n"`) stays native so users can type multi-line messages;
    // when a completion popup IS open, it routes Enter to accept the completion.
    assert_eq!(
        beforeinput_action("insertLineBreak", None, &mut latch, composer, false, false),
        BeforeInputAction::Allow
    );
    assert_eq!(
        beforeinput_action("insertParagraph", None, &mut latch, composer, false, false),
        BeforeInputAction::Allow
    );
    assert_eq!(
        beforeinput_action("insertText", Some("\n"), &mut latch, composer, false, false),
        BeforeInputAction::Allow
    );
    assert_eq!(
        beforeinput_action("insertLineBreak", None, &mut latch, composer, false, true),
        BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, NONE))
    );
    assert_eq!(
        beforeinput_action("insertParagraph", None, &mut latch, composer, false, true),
        BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, NONE))
    );
    assert_eq!(
        beforeinput_action("insertText", Some("\n"), &mut latch, composer, false, true),
        BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, NONE))
    );

    // In Line and Secret fields (login, filter, palette, search), soft-keyboard Enter
    // still submits when not composing, and stays native while composing.
    assert_eq!(
        beforeinput_action("insertLineBreak", None, &mut latch, line, false, false),
        BeforeInputAction::Submit
    );
    assert_eq!(
        beforeinput_action("insertParagraph", None, &mut latch, line, false, false),
        BeforeInputAction::Submit
    );
    assert_eq!(
        beforeinput_action("insertText", Some("\n"), &mut latch, secret, false, false),
        BeforeInputAction::Submit
    );
    assert_eq!(
        beforeinput_action("insertLineBreak", None, &mut latch, line, true, false),
        BeforeInputAction::Allow
    );
    // Multiline paste is never intercepted as Submit.
    assert_eq!(
        beforeinput_action(
            "insertFromPaste",
            Some("a\nb"),
            &mut latch,
            line,
            false,
            false
        ),
        BeforeInputAction::Allow
    );
}

#[test]
fn overlay_field_scale_keeps_minimum_16px_and_exact_scale() {
    for (px, exp_font, exp_scale, exp_inv) in [
        (10u8, 16u8, 10.0 / 16.0, 16.0 / 10.0),
        (15, 16, 0.9375, 16.0 / 15.0),
        (16, 16, 1.0, 1.0),
        (23, 23, 1.0, 1.0),
        (24, 24, 1.0, 1.0),
    ] {
        let (font, scale, inv) = overlay_field_scale(px);
        assert_eq!(font, exp_font, "px={px}");
        assert!((scale - exp_scale).abs() < 1e-12, "px={px} scale={scale}");
        assert!((inv - exp_inv).abs() < 1e-12, "px={px} inv={inv}");
        assert!((scale * inv - 1.0).abs() < 1e-12, "px={px}");
    }
    assert_eq!(overlay_field_scale(6), overlay_field_scale(10));
}

#[test]
fn gesture_focus_opens_keyboard_on_text_taps_and_auto_focus_popups_and_blurs_passive_rows() {
    let target = |kind, label, focused, auto_focus| FieldTarget {
        kind,
        label,
        focused,
        auto_focus,
    };
    let composer_on = target(TextKind::Composer, "Message", true, false);
    let composer_off = target(TextKind::Composer, "Message", false, false);
    let filter = target(
        TextKind::Line(LineKind::Search),
        "Filter rooms",
        true,
        false,
    );
    let palette = target(
        TextKind::Line(LineKind::Search),
        "Find a command",
        true,
        true,
    );
    let info_filter = target(TextKind::Line(LineKind::Search), "Filter", true, false);
    let info_edit = target(TextKind::Line(LineKind::Name), "Room name", true, true);
    let room_addr = target(TextKind::Line(LineKind::Identifier), "Address", true, false);
    let room_encrypt = target(
        TextKind::Line(LineKind::Identifier),
        "Type ENCRYPT",
        true,
        false,
    );
    let login_user = target(TextKind::Line(LineKind::Username), "Username", true, false);
    let login_pass = target(
        TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
        "Password",
        true,
        false,
    );

    let tap_text = GestureFocus::GridTap {
        tapped_text_hit: true,
    };
    let tap_other = GestureFocus::GridTap {
        tapped_text_hit: false,
    };

    // Background work never opens a closed keyboard and never blurs on its own.
    assert!(!should_focus_after_gesture(
        None,
        Some(login_user),
        GestureFocus::None,
        false
    ));
    assert!(!should_blur_after_gesture(
        Some(info_filter),
        Some(info_filter),
        GestureFocus::None,
        true
    ));
    // Background swap while a control already holds DOM focus transfers focus to
    // keep the keyboard open; staying on the same control keeps it; closed stays closed.
    assert_eq!(
        field_focus_plan(
            Some(info_filter),
            Some(composer_on),
            GestureFocus::None,
            true
        ),
        FieldFocusPlan::Focus
    );
    assert_eq!(
        field_focus_plan(
            Some(info_filter),
            Some(info_filter),
            GestureFocus::None,
            true
        ),
        FieldFocusPlan::Keep
    );
    assert_eq!(
        field_focus_plan(
            Some(info_filter),
            Some(composer_on),
            GestureFocus::None,
            false
        ),
        FieldFocusPlan::StayClosed
    );

    // Tapping an already-focused text hit (Login field, RoomFilter, Members filter,
    // or Composer after closing keyboard) always focuses and never blurs.
    for ft in [login_user, composer_on, filter, info_filter] {
        assert!(should_focus_after_gesture(
            Some(ft),
            Some(ft),
            tap_text,
            false
        ));
        assert!(!should_blur_after_gesture(
            Some(ft),
            Some(ft),
            tap_text,
            true
        ));
    }

    // Tapping a room in the sidebar, returning to "Filter rooms", or closing Help/viewer
    // does NOT pop up the keyboard.
    assert!(!should_focus_after_gesture(
        Some(filter),
        Some(composer_on),
        tap_other,
        false
    ));
    assert!(!should_focus_after_gesture(
        Some(composer_on),
        Some(filter),
        tap_other,
        false
    ));
    assert!(!should_focus_after_gesture(
        None,
        Some(composer_on),
        tap_other,
        false
    ));

    // Opening RoomInfo (from closed keyboard or Palette) must NOT auto-focus; opening
    // RoomInfo from Palette via Enter/key or tap BLURS the Palette keyboard!
    assert!(!should_focus_after_gesture(
        Some(composer_off),
        Some(info_filter),
        GestureFocus::KeyOrBar,
        false
    ));
    assert!(!should_focus_after_gesture(
        Some(composer_off),
        Some(info_filter),
        tap_other,
        false
    ));
    assert!(should_blur_after_gesture(
        Some(palette),
        Some(info_filter),
        GestureFocus::KeyOrBar,
        true
    ));
    assert!(should_blur_after_gesture(
        Some(palette),
        Some(info_filter),
        tap_other,
        true
    ));

    // Tapping "▸ Room settings" (both with closed keyboard AND stale was_dom_focused=true),
    // or opening Room settings subviews (Addresses / EncryptConfirm), never focuses and
    // blurs any stale DOM focus.
    for after in [info_filter, room_addr, room_encrypt] {
        assert!(!should_focus_after_gesture(
            Some(info_filter),
            Some(after),
            tap_other,
            false
        ));
        assert!(should_blur_after_gesture(
            Some(info_filter),
            Some(after),
            tap_other,
            true
        ));
    }

    // Inline edit row (e.g. InfoEdit) auto-focuses without needing a second tap.
    assert!(should_focus_after_gesture(
        Some(info_filter),
        Some(info_edit),
        tap_other,
        false
    ));
    assert!(!should_blur_after_gesture(
        Some(info_filter),
        Some(info_edit),
        tap_other,
        true
    ));

    // Send / soft-keyboard Submit (`Preserve`): Login Username -> Password keeps focus
    // open across textarea -> input[password], and stays closed when keyboard was closed.
    assert!(!should_focus_after_gesture(
        Some(composer_on),
        Some(composer_on),
        GestureFocus::Preserve,
        false
    ));
    assert!(!should_focus_after_gesture(
        Some(login_user),
        Some(login_pass),
        GestureFocus::Preserve,
        false
    ));
    assert!(!should_focus_after_gesture(
        Some(composer_on),
        Some(composer_on),
        GestureFocus::Preserve,
        true
    ));
    assert!(should_focus_after_gesture(
        Some(login_user),
        Some(login_pass),
        GestureFocus::Preserve,
        true
    ));
    assert!(!should_blur_after_gesture(
        Some(login_user),
        Some(login_pass),
        GestureFocus::Preserve,
        true
    ));

    // Advancing Username -> Password via key/bar while focused refocuses without blurring.
    assert!(should_focus_after_gesture(
        Some(login_user),
        Some(login_pass),
        GestureFocus::KeyOrBar,
        true
    ));
    assert!(!should_blur_after_gesture(
        Some(login_user),
        Some(login_pass),
        GestureFocus::KeyOrBar,
        true
    ));

    // Opening Palette (☰) opens the keyboard (`auto_focus: true`).
    assert!(should_focus_after_gesture(
        Some(composer_on),
        Some(palette),
        GestureFocus::KeyOrBar,
        false
    ));
    // Tapping "Line break" in Palette returns to Composer across #field-line -> #field-text:
    // must not blur and must synchronously focus #field-text to keep the keyboard open.
    assert!(!should_blur_after_gesture(
        Some(palette),
        Some(composer_on),
        tap_other,
        true
    ));
    assert!(should_focus_after_gesture(
        Some(palette),
        Some(composer_on),
        tap_other,
        true
    ));
    assert_eq!(
        field_focus_plan(Some(palette), Some(composer_on), tap_other, true),
        FieldFocusPlan::Focus
    );

    // Returning to "Filter rooms" from Palette via Enter/key blurs Palette keyboard.
    assert!(should_blur_after_gesture(
        Some(palette),
        Some(filter),
        GestureFocus::KeyOrBar,
        true
    ));

    // Moving to Timeline (`focused: false`) or a popup without text (`None`) never focuses.
    assert!(!should_focus_after_gesture(
        Some(composer_on),
        Some(composer_off),
        tap_other,
        true
    ));
    assert!(!should_focus_after_gesture(
        Some(login_pass),
        None,
        tap_text,
        true
    ));
}

#[test]
fn active_room_filter_keeps_focus_while_passive_still_blurs() {
    let target = |kind, label, focused, auto_focus| FieldTarget {
        kind,
        label,
        focused,
        auto_focus,
    };
    let composer = target(TextKind::Composer, "Message", true, false);
    let palette = target(
        TextKind::Line(LineKind::Search),
        "Find a command",
        true,
        true,
    );
    let search = target(TextKind::Line(LineKind::Search), "Find in room", true, true);
    let filter_active = target(TextKind::Line(LineKind::Search), "Filter rooms", true, true);
    let filter_passive = target(
        TextKind::Line(LineKind::Search),
        "Filter rooms",
        true,
        false,
    );
    let info_filter = target(TextKind::Line(LineKind::Search), "Filter", true, false);
    let tap_other = GestureFocus::GridTap {
        tapped_text_hit: false,
    };

    // Palette -> active RoomFilter under Preserve (Gboard Go), KeyOrBar (↵ / Esc),
    // and GridTap (tapping the palette row) keeps #field-line focused without blurring.
    for gesture in [GestureFocus::Preserve, GestureFocus::KeyOrBar, tap_other] {
        assert!(!should_blur_after_gesture(
            Some(palette),
            Some(filter_active),
            gesture,
            true
        ));
        assert_eq!(
            field_focus_plan(Some(palette), Some(filter_active), gesture, true),
            FieldFocusPlan::Keep,
            "gesture={gesture:?}"
        );
    }

    // Search -> active RoomFilter under KeyOrBar (Esc) keeps #field-line focused.
    assert!(!should_blur_after_gesture(
        Some(search),
        Some(filter_active),
        GestureFocus::KeyOrBar,
        true
    ));
    assert_eq!(
        field_focus_plan(
            Some(search),
            Some(filter_active),
            GestureFocus::KeyOrBar,
            true
        ),
        FieldFocusPlan::Keep
    );

    // Composer or passive RoomFilter -> active RoomFilter under KeyOrBar (Ctrl-K)
    // focuses #field-line even when DOM focus started closed.
    for before in [composer, filter_passive] {
        assert_eq!(
            field_focus_plan(
                Some(before),
                Some(filter_active),
                GestureFocus::KeyOrBar,
                false
            ),
            FieldFocusPlan::Focus,
            "before={before:?}"
        );
    }

    // Passive RoomFilter ("Close chat" / after blur) and Room info "Filter" from
    // Palette STILL blur.
    for passive in [filter_passive, info_filter] {
        for gesture in [GestureFocus::Preserve, GestureFocus::KeyOrBar, tap_other] {
            assert!(
                should_blur_after_gesture(Some(palette), Some(passive), gesture, true),
                "passive={passive:?}, gesture={gesture:?}"
            );
            assert_eq!(
                field_focus_plan(Some(palette), Some(passive), gesture, true),
                FieldFocusPlan::Release,
                "passive={passive:?}, gesture={gesture:?}"
            );
        }
    }
}

// --- Phase 3, D5: "Enter on phones" ------------------------------------------------

#[test]
fn the_composers_return_key_says_send_only_with_the_setting() {
    let off = attrs_for_phone(TextKind::Composer, EnterHint::Send, false);
    let on = attrs_for_phone(TextKind::Composer, EnterHint::Send, true);
    assert_eq!(off.enter_key_hint, "enter");
    assert_eq!(on.enter_key_hint, "send");
    assert_eq!(attrs_for(TextKind::Composer, EnterHint::Send), off);
    // One-line and secret fields keep the engine's hint, whatever the setting.
    for kind in [
        TextKind::Line(LineKind::Search),
        TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
    ] {
        assert_eq!(
            attrs_for_phone(kind, EnterHint::Search, true),
            attrs_for_phone(kind, EnterHint::Search, false)
        );
    }
}

fn route(
    ev: &KeyDown<'_>,
    kind: TextKind,
    latch: &mut ModifierLatch,
    coarse: bool,
    completion: bool,
    hw: &mut HardwareKeyboard,
    sends: bool,
) -> FieldKeyAction {
    route_field_key_for(ev, latch, kind, false, coarse, completion, hw, sends)
}

/// A Return that stays down, on a keyboard of its own beside a touch screen: the app is
/// told so of every field, and a message is sent once.
#[test]
fn a_return_that_is_held_down_stays_one_in_every_field() {
    let pressed = KeyDown {
        key_code: 13,
        ..down("Enter", "Enter")
    };
    let held = KeyDown {
        repeat: true,
        ..pressed
    };
    let repeats = |modifiers| {
        FieldKeyAction::Engine(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..KeyEvent::new(KeyCode::Enter, modifiers)
        })
    };
    let mut latch = ModifierLatch::default();
    let mut hw = HardwareKeyboard::default();
    let lines = [
        TextKind::Line(LineKind::Prose),
        TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
    ];
    for kind in lines {
        for coarse in [true, false] {
            let shift = KeyDown {
                shift: true,
                ..held
            };
            for key in [&held, &shift] {
                let to = route(key, kind, &mut latch, coarse, false, &mut hw, false);
                assert_eq!(to, repeats(NONE), "{kind:?}, coarse: {coarse}");
            }
        }
    }
    let composer = TextKind::Composer;
    let completion = route(&held, composer, &mut latch, true, true, &mut hw, true);
    assert_eq!(completion, repeats(NONE));
    let desktop = route(&held, composer, &mut latch, false, false, &mut hw, true);
    assert_eq!(desktop, repeats(NONE));
    let first = route(&pressed, composer, &mut latch, true, false, &mut hw, true);
    assert_eq!(first, FieldKeyAction::Submit);
    let more = route(&held, composer, &mut latch, true, false, &mut hw, true);
    assert_eq!(more, FieldKeyAction::Ignore);
}

#[test]
fn phone_enter_on_phones_matrix_for_keydown() {
    let enter = KeyDown {
        key_code: 13,
        ..down("Enter", "Enter")
    };
    let shift_enter = KeyDown {
        shift: true,
        ..enter
    };
    let composer = TextKind::Composer;
    let mut latch = ModifierLatch::default();
    let mut hw = HardwareKeyboard::default();
    let submit = FieldKeyAction::Submit;
    let native = FieldKeyAction::Native;
    // The default: Return is a line break on a phone's keyboard.
    assert_eq!(
        route(&enter, composer, &mut latch, true, false, &mut hw, false),
        native
    );
    // The setting: Return sends, with no line break inserted (even in an empty box:
    // the engine's Submit does nothing then).
    assert_eq!(
        route(&enter, composer, &mut latch, true, false, &mut hw, true),
        submit
    );
    // Shift-Return stays a line break in both.
    assert_eq!(
        route(
            &shift_enter,
            composer,
            &mut latch,
            true,
            false,
            &mut hw,
            true
        ),
        native
    );
    // An open completion takes Return for itself.
    assert_eq!(
        route(&enter, composer, &mut latch, true, true, &mut hw, true),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );
    // Alt-Return (a hardware chord, or the key bar's Alt) goes to the engine: the line
    // break action.
    let alt_enter = KeyDown { alt: true, ..enter };
    assert_eq!(
        route(&alt_enter, composer, &mut latch, true, false, &mut hw, true),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, ALT))
    );
    // A fine pointer (desktop): physical Return sends as before, the setting or not.
    for sends in [false, true] {
        assert_eq!(
            route(&enter, composer, &mut latch, false, false, &mut hw, sends),
            FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
        );
    }
    // One-line and secret fields: Return goes to the engine, the setting or not.
    for kind in [
        TextKind::Line(LineKind::Search),
        TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
    ] {
        for sends in [false, true] {
            assert_eq!(
                route(&enter, kind, &mut latch, true, false, &mut hw, sends),
                FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
            );
        }
    }
    // An active hardware keyboard (a letter seen with no soft keyboard open): Return
    // is the desktop's, unchanged by the setting.
    let letter = KeyDown {
        key_code: 65,
        ..down("a", "KeyA")
    };
    let mut seen = HardwareKeyboard::default();
    let _ = route(&letter, composer, &mut latch, true, false, &mut seen, true);
    assert!(seen.is_active());
    assert_eq!(
        route(&enter, composer, &mut latch, true, false, &mut seen, true),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );
    // Composing: left to the input method.
    assert_eq!(
        route_field_key_for(
            &enter, &mut latch, composer, true, true, false, &mut hw, true
        ),
        native
    );
    // A latched Alt: the chord goes to the engine as Alt-Return.
    latch.alt = LatchState::Latched;
    assert_eq!(
        route(&enter, composer, &mut latch, true, false, &mut hw, true),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, ALT))
    );
    assert_eq!(latch.alt, LatchState::Off, "one-shot latch consumed");
}

fn before(
    input_type: &str,
    data: Option<&str>,
    latch: &mut ModifierLatch,
    kind: TextKind,
    composing: bool,
    completion: bool,
    phone: PhoneKeyboard,
) -> BeforeInputAction {
    beforeinput_action_for(input_type, data, latch, kind, composing, completion, phone)
}

#[test]
fn phone_enter_on_phones_matrix_for_beforeinput() {
    let composer = TextKind::Composer;
    let sends = PhoneKeyboard {
        coarse_pointer: true,
        hardware_active: false,
        enter_sends: true,
    };
    let breaks = PhoneKeyboard {
        enter_sends: false,
        ..sends
    };
    let breaks_in = [
        ("insertLineBreak", None),
        ("insertParagraph", None),
        ("insertText", Some("\n")),
    ];
    for (kind, data) in breaks_in {
        let mut latch = ModifierLatch::default();
        // The default: the line break is inserted. With the setting: it sends.
        assert_eq!(
            before(kind, data, &mut latch, composer, false, false, breaks),
            BeforeInputAction::Allow
        );
        assert_eq!(
            before(kind, data, &mut latch, composer, false, false, sends),
            BeforeInputAction::Submit
        );
        // An open completion takes it first, before the setting.
        assert_eq!(
            before(kind, data, &mut latch, composer, false, true, sends),
            BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, NONE))
        );
        // Composing: untouched.
        assert_eq!(
            before(kind, data, &mut latch, composer, true, false, sends),
            BeforeInputAction::Allow
        );
        // A hardware keyboard or a fine pointer: the setting does not apply.
        for phone in [
            PhoneKeyboard {
                hardware_active: true,
                ..sends
            },
            PhoneKeyboard {
                coarse_pointer: false,
                ..sends
            },
        ] {
            assert_eq!(
                before(kind, data, &mut latch, composer, false, false, phone),
                BeforeInputAction::Allow
            );
        }
        // A latched Alt goes with the line break: Alt-Return, whatever the setting,
        // and the one-shot latch is spent.
        for phone in [breaks, sends] {
            let mut latch = ModifierLatch {
                alt: LatchState::Latched,
                ..ModifierLatch::default()
            };
            assert_eq!(
                before(kind, data, &mut latch, composer, false, false, phone),
                BeforeInputAction::Key(KeyEvent::new(KeyCode::Enter, ALT))
            );
            assert_eq!(latch.alt, LatchState::Off);
        }
        // One-line and secret fields still submit.
        for line in [
            TextKind::Line(LineKind::Search),
            TextKind::Secret {
                masked: true,
                kind: SecretKind::LoginPassword,
            },
        ] {
            let mut latch = ModifierLatch::default();
            for phone in [breaks, sends] {
                assert_eq!(
                    before(kind, data, &mut latch, line, false, false, phone),
                    BeforeInputAction::Submit
                );
            }
        }
    }
    // Typed letters with a latched Ctrl still become chords, the setting aside.
    let mut latch = ModifierLatch {
        ctrl: LatchState::Latched,
        ..ModifierLatch::default()
    };
    assert_eq!(
        before(
            "insertText",
            Some("P"),
            &mut latch,
            composer,
            false,
            false,
            sends
        ),
        BeforeInputAction::Key(KeyEvent::new(KeyCode::Char('p'), CTRL))
    );
    // Everything else is allowed.
    let mut latch = ModifierLatch::default();
    assert_eq!(
        before(
            "insertFromPaste",
            Some("x"),
            &mut latch,
            composer,
            false,
            false,
            sends
        ),
        BeforeInputAction::Allow
    );
}

#[test]
fn composition_guard_ignores_enter_within_50ms_of_compositionend() {
    let mut guard = CompositionGuard::default();
    assert!(!guard.ignores_enter(100.0));

    guard.on_composition_end(1000.0);
    // 0 ms and 10 ms after compositionend are ignored; 50 ms and 60 ms are not.
    assert!(guard.ignores_enter(1000.0));
    assert!(guard.ignores_enter(1010.0));
    assert!(guard.ignores_enter(1049.9));
    assert!(!guard.ignores_enter(1050.0));
    assert!(!guard.ignores_enter(1060.0));
    // Backwards clocks and NaN never match.
    assert!(!guard.ignores_enter(999.0));
    assert!(!guard.ignores_enter(f64::NAN));

    // route_field_key_guarded returns FieldKeyAction::Ignore at +10ms (without
    // touching the latch or submitting) and routes Enter normally at +60ms.
    let mut latch = ModifierLatch {
        ctrl: LatchState::Latched,
        ..ModifierLatch::default()
    };
    let mut hw = HardwareKeyboard::default();
    let enter = down("Enter", "Enter");
    assert_eq!(
        route_field_key_guarded(
            &enter,
            &mut latch,
            TextKind::Composer,
            false,
            false,
            false,
            &mut hw,
            false,
            guard,
            1010.0,
        ),
        FieldKeyAction::Ignore
    );
    assert_eq!(latch.ctrl, LatchState::Latched);
    latch.clear_latched();
    assert_eq!(
        route_field_key_guarded(
            &enter,
            &mut latch,
            TextKind::Composer,
            false,
            false,
            false,
            &mut hw,
            false,
            guard,
            1060.0,
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );

    // New compositionstart or clear resets the guard.
    guard.on_composition_start();
    assert!(!guard.ignores_enter(1010.0));
    guard.on_composition_end(2000.0);
    assert!(guard.ignores_enter(2010.0));
    guard.clear();
    assert!(!guard.ignores_enter(2010.0));
}

#[test]
fn the_enter_right_after_an_accent_or_after_another_key_is_the_users() {
    let enter = KeyDown {
        key_code: 13,
        ..down("Enter", "Enter")
    };
    let ime = |key| KeyDown {
        composing: true,
        key_code: 229,
        ..down(key, "")
    };
    let dead = down("Dead", "Equal");
    let guard = |before: &[KeyDown<'_>], after: &[KeyDown<'_>]| {
        let mut guard = CompositionGuard::new(true);
        for key in before {
            guard.on_key(key);
        }
        guard.on_composition_start();
        guard.on_key(&ime("e"));
        guard.on_composition_end(1000.0);
        for key in after {
            assert!(!guard.ignores(key, 1005.0), "{}", key.key);
            guard.on_key(key);
        }
        guard.ignores(&enter, 1010.0)
    };
    // An input method's candidate: its Enter comes as a key of its own.
    assert!(guard(&[ime("n")], &[]));
    assert!(guard(&[ime("n")], &[down("Shift", "ShiftLeft")]));
    // Safari's usual order: it comes as the input method's, and the next Enter sends.
    assert!(!guard(
        &[ime("n")],
        &[KeyDown {
            key_code: 229,
            ..enter
        }]
    ));
    assert!(!guard(&[ime("n")], &[down("a", "KeyA")]));
    // "é" from a dead key: whoever is quick sends it.
    assert!(!guard(&[dead], &[]));
    assert!(!guard(&[dead, down("Shift", "ShiftLeft")], &[]));
    // A dead key that was given up says nothing about the next word.
    assert!(guard(&[dead, down("a", "KeyA"), ime("n")], &[]));

    // The composition of a dead key that begins before the key is sent.
    let mut early = CompositionGuard::new(true);
    early.on_composition_start();
    early.on_key(&KeyDown {
        composing: true,
        ..dead
    });
    early.on_composition_end(1000.0);
    assert!(!early.ignores(&enter, 1010.0));
    // And not for the one after it.
    early.on_composition_start();
    early.on_composition_end(2000.0);
    assert!(early.ignores(&enter, 2010.0));
}

#[test]
fn hybrid_pointer_modality_drives_auto_field_presentation() {
    // Auto follows last_pointer_is_touch over coarse_media:
    // - iPad + mouse: coarse_media=true, last_pointer_is_touch=Some(false) -> Hidden
    // - touch laptop: coarse_media=false, last_pointer_is_touch=Some(true) -> Overlay
    assert_eq!(
        FieldMode::Auto.presentation_for(true, None),
        FieldPresentation::Overlay
    );
    assert_eq!(
        FieldMode::Auto.presentation_for(true, Some(false)),
        FieldPresentation::Hidden
    );
    assert_eq!(
        FieldMode::Auto.presentation_for(false, None),
        FieldPresentation::Desktop
    );
    assert_eq!(
        FieldMode::Auto.presentation_for(false, Some(false)),
        FieldPresentation::Desktop
    );
    assert_eq!(
        FieldMode::Auto.presentation_for(false, Some(true)),
        FieldPresentation::Overlay
    );
    // Always and Never override both media and last pointer type.
    for (coarse, touch) in [
        (false, None),
        (false, Some(true)),
        (true, None),
        (true, Some(false)),
    ] {
        assert_eq!(
            FieldMode::Always.presentation_for(coarse, touch),
            FieldPresentation::Bar
        );
        assert_eq!(
            FieldMode::Never.presentation_for(coarse, touch),
            FieldPresentation::Hidden
        );
    }

    // PointerModality state transitions: unknown/pen ignored, media change resets override.
    let mut modality = PointerModality::new(false);
    assert!(!modality.effective_touch());
    assert!(!modality.observe_pointer_type("pen"));
    assert!(!modality.effective_touch());
    assert!(modality.observe_pointer_type("touch"));
    assert!(modality.effective_touch());
    assert!(!modality.observe_pointer_type("touch"));
    assert_eq!(
        FieldMode::Auto.presentation_for_modality(modality, false),
        FieldPresentation::Overlay
    );
    assert!(modality.observe_pointer_type("mouse"));
    assert!(!modality.effective_touch());
    for keybar_suppressed in [false, true] {
        assert_eq!(
            FieldMode::Auto.presentation_for_modality(modality, keybar_suppressed),
            FieldPresentation::Desktop
        );
    }
    modality.on_coarse_media_change(true);
    assert!(modality.effective_touch());
    assert_eq!(modality.last_pointer_is_touch, None);
    // mr.keybar=never fallback still yields Bar when effective_touch is true.
    assert_eq!(
        FieldMode::Auto.presentation_for_modality(modality, true),
        FieldPresentation::Bar
    );
}

#[test]
fn pending_composition_read_handles_arm_take_and_cancel() {
    let mut pending = PendingCompositionRead::default();
    assert!(!pending.take_if_armed(0));
    assert!(!pending.take_if_armed(1));

    let g1 = pending.arm();
    // Matching generation consumes once; second take fails.
    assert!(!pending.take_if_armed(g1 + 1));
    assert!(pending.take_if_armed(g1));
    assert!(!pending.take_if_armed(g1));

    // Cancel (e.g. Send, Esc, room change) prevents a late tick from consuming.
    let g2 = pending.arm();
    pending.cancel();
    assert!(!pending.take_if_armed(g2));

    // Re-arming yields a fresh generation distinct from prior ones.
    let g3 = pending.arm();
    assert_ne!(g3, g2);
    assert!(!pending.take_if_armed(g2));
    assert!(pending.take_if_armed(g3));
}

#[test]
fn desktop_safari_ua_detection_excludes_ios_and_non_safari() {
    assert!(is_desktop_safari_ua(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Safari/605.1.15",
        0,
    ));
    // iPadOS desktop-mode Safari reports Macintosh + maxTouchPoints > 1.
    assert!(!is_desktop_safari_ua(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Safari/605.1.15",
        5,
    ));
    // iPhone / iPad / iPod Safari.
    assert!(!is_desktop_safari_ua(
        "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1",
        5,
    ));
    assert!(!is_desktop_safari_ua(
        "Mozilla/5.0 (iPad; CPU OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1",
        5,
    ));
    // Android Chrome, desktop Chrome, Chromium, Firefox, Edge, Opera, iOS CriOS/FxiOS/EdgiOS.
    assert!(!is_desktop_safari_ua(
        "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36",
        5,
    ));
    assert!(!is_desktop_safari_ua(
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
        0,
    ));
    assert!(!is_desktop_safari_ua(
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chromium/126.0.0.0 Safari/537.36",
        0,
    ));
    assert!(!is_desktop_safari_ua(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:128.0) Gecko/20100101 Firefox/128.0",
        0,
    ));
    assert!(!is_desktop_safari_ua(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 Edg/126.0.0.0",
        0,
    ));
    assert!(!is_desktop_safari_ua(
        "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/126.0.0.0 Mobile/15E148 Safari/604.1",
        5,
    ));
    assert!(!is_desktop_safari_ua(
        "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/128.0 Mobile/15E148 Safari/605.1.15",
        5,
    ));
    assert!(!is_desktop_safari_ua(
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 OPR/112.0.0.0",
        0,
    ));
}

#[test]
fn disabled_composition_guard_never_ignores_immediate_post_compositionend_enter() {
    let mut guard = CompositionGuard::new(false);
    guard.on_composition_start();
    guard.on_composition_end(1000.0);
    assert!(!guard.ignores_enter(1000.0));
    assert!(!guard.ignores_enter(1005.0));

    // Chrome / Android Gboard order: immediate keydown("Enter", isComposing=false) within 5 ms
    // routes normally instead of being dropped.
    let mut latch = ModifierLatch::default();
    let mut hw = HardwareKeyboard::default();
    let enter = KeyDown {
        key_code: 13,
        ..down("Enter", "Enter")
    };
    assert_eq!(
        route_field_key_guarded(
            &enter,
            &mut latch,
            TextKind::Composer,
            false,
            false,
            false,
            &mut hw,
            false,
            guard,
            1005.0,
        ),
        FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE))
    );
    assert_eq!(
        route_field_key_guarded(
            &enter,
            &mut latch,
            TextKind::Composer,
            false,
            true,
            false,
            &mut hw,
            true,
            guard,
            1005.0,
        ),
        FieldKeyAction::Submit
    );
}

/// The key bar's `↵` alone in the message box: a composition is given up first, as
/// for Enter, and the keyboard stays as it was whether `↵` broke the line or sent
/// (open stays open, closed stays closed).
#[test]
fn the_bar_enter_cancels_a_composition_and_leaves_the_keyboard_as_it_is() {
    for event in [
        InputEvent::Shell(ShellCommand::Enter),
        InputEvent::Shell(ShellCommand::Submit),
        InputEvent::Shell(ShellCommand::SendComposer),
        InputEvent::Key(KeyEvent::new(KeyCode::Enter, NONE)),
        InputEvent::Key(KeyEvent::new(KeyCode::Enter, ALT)),
        InputEvent::Key(KeyEvent::new(KeyCode::Esc, NONE)),
        InputEvent::Paste("x".to_owned()),
        InputEvent::FocusLost,
    ] {
        assert!(cancels_composition(&event), "{event:?}");
    }
    for event in [
        InputEvent::Shell(ShellCommand::Palette),
        InputEvent::Shell(ShellCommand::Paste),
        InputEvent::Shell(ShellCommand::FocusText),
        InputEvent::Key(KeyEvent::new(KeyCode::Left, NONE)),
        InputEvent::Key(KeyEvent::new(KeyCode::Char('a'), NONE)),
        InputEvent::Edit {
            text: "a".to_owned(),
            cursor: 1,
        },
        InputEvent::FocusGained,
    ] {
        assert!(!cancels_composition(&event), "{event:?}");
    }

    // The bar's keys are `KeyOrBar` gestures; the composer stays the target.
    let composer = FieldTarget {
        kind: TextKind::Composer,
        label: "Message",
        focused: true,
        auto_focus: false,
    };
    let bar = GestureFocus::KeyOrBar;
    // Open: it stays focused (nothing to focus again) and is never blurred.
    assert!(!should_focus_after_gesture(
        Some(composer),
        Some(composer),
        bar,
        true
    ));
    assert!(!should_blur_after_gesture(
        Some(composer),
        Some(composer),
        bar,
        true
    ));
    // Closed: it is not opened.
    assert!(!should_focus_after_gesture(
        Some(composer),
        Some(composer),
        bar,
        false
    ));
}

#[test]
fn paste_text_preserve_keeps_secret_focus_and_does_not_pop_unfocused_keyboard() {
    let password = FieldTarget {
        kind: TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
        label: "Password",
        focused: true,
        auto_focus: false,
    };
    let recovery = FieldTarget {
        kind: TextKind::Secret {
            masked: false,
            kind: SecretKind::OneOffSecret,
        },
        label: "Recovery key",
        focused: true,
        auto_focus: false,
    };
    for target in [password, recovery] {
        assert!(!should_blur_after_gesture(
            Some(target),
            Some(target),
            GestureFocus::Preserve,
            true,
        ));
        assert!(!should_focus_after_gesture(
            Some(target),
            Some(target),
            GestureFocus::Preserve,
            false,
        ));
    }
}

const COMPOSER: FieldTarget = FieldTarget {
    kind: TextKind::Composer,
    label: "Message",
    focused: true,
    auto_focus: false,
};
const ROOM_FILTER: FieldTarget = FieldTarget {
    kind: TextKind::Line(LineKind::Search),
    label: "Filter rooms",
    focused: true,
    auto_focus: false,
};
const TAP_TEXT: GestureFocus = GestureFocus::GridTap {
    tapped_text_hit: true,
};
const TAP_OTHER: GestureFocus = GestureFocus::GridTap {
    tapped_text_hit: false,
};

#[test]
fn a_field_without_the_focus_gets_the_new_value_but_never_a_caret() {
    // The keyboard is closed and stays closed: a tap on a room (the composer gets
    // the other room's draft), a tap on "‹ Rooms" (the room filter), a key on the grid,
    // the Send block, a tick or a Matrix event. Until 1.6.1 the value sync set the
    // caret all the same, and on iOS that focused the control inside the tap and woke
    // the keyboard's accessory bar with no keyboard under it.
    for (before, after) in [(COMPOSER, COMPOSER), (COMPOSER, ROOM_FILTER)] {
        for gesture in [
            GestureFocus::None,
            TAP_OTHER,
            GestureFocus::KeyOrBar,
            GestureFocus::Preserve,
        ] {
            let plan = field_focus_plan(Some(before), Some(after), gesture, false);
            assert_eq!(plan, FieldFocusPlan::StayClosed, "{gesture:?}");
            assert!(!plan.may_set_caret(false), "{gesture:?}");
            assert!(!plan.ends_focused(), "{gesture:?}");
            // A new value: the caret is left alone.
            assert_eq!(
                caret_for_value_sync(
                    plan.may_set_caret(false),
                    "draft in #rust",
                    (None, None),
                    "",
                    0
                ),
                None,
                "{gesture:?}"
            );
            // The same text with the caret elsewhere: also left alone.
            assert_eq!(
                caret_for_value_sync(
                    plan.may_set_caret(false),
                    "hello",
                    (Some(5), Some(5)),
                    "hello",
                    0
                ),
                None,
                "{gesture:?}"
            );
        }
    }
    // With the focus, the same new value would have its caret set.
    assert_eq!(
        caret_for_value_sync(true, "draft in #rust", (None, None), "", 0),
        Some(0)
    );
}

#[test]
fn a_field_about_to_be_blurred_gets_no_caret_first() {
    let palette = FieldTarget {
        kind: TextKind::Line(LineKind::Search),
        label: "Find a command",
        focused: true,
        auto_focus: true,
    };
    let info_filter = FieldTarget {
        kind: TextKind::Line(LineKind::Search),
        label: "Filter",
        focused: true,
        auto_focus: false,
    };
    let composer_off = FieldTarget {
        focused: false,
        ..COMPOSER
    };
    for (before, after, gesture) in [
        // Room info from the palette: the palette's keyboard is closed.
        (Some(palette), Some(info_filter), GestureFocus::KeyOrBar),
        (Some(palette), Some(info_filter), TAP_OTHER),
        // A tap on the timeline: the composer is not focused any more.
        (Some(COMPOSER), Some(composer_off), TAP_OTHER),
        (Some(COMPOSER), Some(composer_off), GestureFocus::None),
    ] {
        let plan = field_focus_plan(before, after, gesture, true);
        assert_eq!(plan, FieldFocusPlan::Release, "{gesture:?}");
        assert!(!plan.may_set_caret(true), "{gesture:?}");
        assert!(!plan.ends_focused(), "{gesture:?}");
        assert_eq!(
            caret_for_value_sync(plan.may_set_caret(true), "room", (None, None), "", 0),
            None,
            "{gesture:?}"
        );
    }
    // No target at all: released too.
    assert_eq!(
        field_focus_plan(Some(COMPOSER), None, TAP_OTHER, true),
        FieldFocusPlan::Release
    );
}

/// What the keyboard still sends was typed for the secret, not for the field that is there
/// now.
#[test]
fn the_focus_does_not_go_on_by_itself_from_a_secret_to_another_field() {
    let secret = |kind, label| FieldTarget {
        kind,
        label,
        focused: true,
        auto_focus: true,
    };
    let name = FieldTarget {
        kind: TextKind::Line(LineKind::Username),
        label: "Username",
        focused: true,
        auto_focus: true,
    };
    let secrets = [
        secret(TextKind::RECOVERY_KEY, "Recovery key"),
        secret(TextKind::ACCOUNT_PASSWORD, "Password"),
        secret(TextKind::PASSPHRASE, "Passphrase"),
        secret(TextKind::PASSPHRASE, "Again"),
    ];
    for before in secrets {
        for after in [COMPOSER, name].into_iter().chain(secrets) {
            let same = before == after;
            assert_eq!(
                field_focus_plan(Some(before), Some(after), GestureFocus::None, true),
                if same {
                    FieldFocusPlan::Keep
                } else {
                    FieldFocusPlan::Release
                },
                "{} to {}",
                before.label,
                after.label
            );
            // The user's own way there keeps the keyboard open.
            for gesture in [GestureFocus::Preserve, GestureFocus::KeyOrBar] {
                assert!(
                    field_focus_plan(Some(before), Some(after), gesture, true).ends_focused(),
                    "{} to {}",
                    before.label,
                    after.label
                );
            }
        }
    }
}

/// `#field` is written in one place, and what it holds is asked about there: an open
/// composition keeps its text only as long as that is for the same place.
#[test]
fn whatever_writes_the_field_asks_whether_what_it_holds_is_stale() {
    let shell = include_str!("../shell.rs");
    let files = [
        include_str!("../shell/grid.rs"),
        include_str!("../shell/input.rs"),
        include_str!("../shell/notifications.rs"),
        include_str!("../shell/overlays.rs"),
        include_str!("../shell/pictures.rs"),
        include_str!("../shell/session.rs"),
        include_str!("../shell/start.rs"),
        include_str!("../shell/window.rs"),
    ];
    let modules = shell.lines().filter(|line| line.starts_with("mod "));
    assert_eq!(modules.count(), files.len(), "a file of shell/ is missing");
    let shell = [shell, &files.concat()].concat();
    let (before, rest) = shell.split_once("fn sync_field(").expect("the function");
    let (body, after) = rest.split_once("\n    }\n").expect("its end");
    assert!(body.contains(".take_field_stale()") && body.contains("force_sync || stale"));
    for elsewhere in [before, after] {
        let code: String = elsewhere.split_whitespace().collect();
        for other in [".take_field_stale()", "self.field.sync(", "field().sync("] {
            assert!(!code.contains(other), "{other}");
        }
    }
}

#[test]
fn a_field_the_gesture_focuses_gets_its_caret_only_after_the_focus() {
    // A tap on the drawn composer with the keyboard closed: `.focus()` comes first,
    // then the caret; the value sync before it sets none.
    let plan = field_focus_plan(Some(COMPOSER), Some(COMPOSER), TAP_TEXT, false);
    assert_eq!(plan, FieldFocusPlan::Focus);
    assert!(plan.ends_focused());
    assert!(!plan.may_set_caret(false));
    assert_eq!(
        caret_for_value_sync(plan.may_set_caret(false), "", (None, None), "draft", 5),
        None
    );
    // Login: Username -> Password with the keyboard open moves the focus to the
    // password input; the input gets no caret before it has the focus.
    let user = FieldTarget {
        kind: TextKind::Line(LineKind::Username),
        label: "Username",
        focused: true,
        auto_focus: false,
    };
    let pass = FieldTarget {
        kind: TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
        label: "Password",
        focused: true,
        auto_focus: false,
    };
    let swap = field_focus_plan(Some(user), Some(pass), GestureFocus::Preserve, true);
    assert_eq!(swap, FieldFocusPlan::Focus);
    assert!(!swap.may_set_caret(false));
    // A tap on the composer while its control has the focus already: as before.
    let again = field_focus_plan(Some(COMPOSER), Some(COMPOSER), TAP_TEXT, true);
    assert_eq!(again, FieldFocusPlan::Focus);
    assert!(again.may_set_caret(true));
    assert_eq!(
        caret_for_value_sync(again.may_set_caret(true), "", (None, None), "draft", 5),
        Some(5)
    );
}

#[test]
fn a_focused_field_that_keeps_the_focus_follows_the_apps_caret_as_before() {
    let plan = field_focus_plan(Some(COMPOSER), Some(COMPOSER), GestureFocus::None, true);
    assert_eq!(plan, FieldFocusPlan::Keep);
    assert!(plan.ends_focused());
    assert!(plan.may_set_caret(true));
    // The other control (the hidden password input) has no focus: no caret.
    assert!(!plan.may_set_caret(false));

    // A new value: the app's caret, in UTF-16 units.
    assert_eq!(
        caret_for_value_sync(true, "hel", (Some(3), Some(3)), "hello", 5),
        Some(5)
    );
    assert_eq!(
        caret_for_value_sync(true, "", (None, None), "a😀b", 5),
        Some(3)
    );
    // The same text, a collapsed caret elsewhere (a click into the drawn composer).
    assert_eq!(
        caret_for_value_sync(true, "hello", (Some(0), Some(0)), "hello", 5),
        Some(5)
    );
    // The same text and caret, a range the user selected, or no selection read.
    assert_eq!(
        caret_for_value_sync(true, "hello", (Some(5), Some(5)), "hello", 5),
        None
    );
    assert_eq!(
        caret_for_value_sync(true, "hello", (Some(0), Some(5)), "hello", 2),
        None
    );
    assert_eq!(
        caret_for_value_sync(true, "hello", (None, None), "hello", 2),
        None
    );
}

#[test]
fn field_sync_skips_only_identical_non_secret_idle_snapshots() {
    let snap = |text: &str, cursor: usize, focused: Option<FieldElement>| {
        SyncedFieldSnapshot::from_non_secret(
            COMPOSER,
            text,
            cursor,
            "Send",
            !text.is_empty(),
            EnterHint::Send,
            true,
            focused,
            false,
        )
    };
    let a = snap("hello", 5, Some(FieldElement::TextArea));
    assert!(can_skip_field_sync(a, a, GestureFocus::None, false));
    // Forced resync or user gesture always runs DOM sync.
    assert!(!can_skip_field_sync(a, a, GestureFocus::None, true));
    assert!(!can_skip_field_sync(a, a, TAP_TEXT, false));
    // Any change in text, cursor, or DOM focus invalidates the skip.
    assert!(!can_skip_field_sync(
        a,
        snap("hello!", 6, Some(FieldElement::TextArea)),
        GestureFocus::None,
        false
    ));
    assert!(!can_skip_field_sync(
        a,
        snap("hello", 2, Some(FieldElement::TextArea)),
        GestureFocus::None,
        false
    ));
    assert!(!can_skip_field_sync(
        a,
        snap("hello", 5, None),
        GestureFocus::None,
        false
    ));
    // Secrets never produce a cacheable snapshot.
    let secret = FieldTarget {
        kind: TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
        label: "Password",
        focused: true,
        auto_focus: false,
    };
    let s = SyncedFieldSnapshot::from_non_secret(
        secret,
        "pass",
        4,
        "Log in",
        true,
        EnterHint::Go,
        true,
        Some(FieldElement::SecretInput),
        false,
    );
    assert!(s.is_none());
    assert!(!can_skip_field_sync(s, s, GestureFocus::None, false));
}

#[test]
fn swap_while_dom_focused_never_returns_keep_across_gestures() {
    let user = FieldTarget {
        kind: TextKind::Line(LineKind::Username),
        label: "Username",
        focused: true,
        auto_focus: false,
    };
    let pass = FieldTarget {
        kind: TextKind::Secret {
            masked: true,
            kind: SecretKind::LoginPassword,
        },
        label: "Password",
        focused: true,
        auto_focus: false,
    };
    let info_filter = FieldTarget {
        kind: TextKind::Line(LineKind::Search),
        label: "Filter",
        focused: true,
        auto_focus: false,
    };
    for (before, after) in [
        (info_filter, COMPOSER),
        (COMPOSER, info_filter),
        (user, pass),
    ] {
        for gesture in [
            GestureFocus::None,
            GestureFocus::Preserve,
            GestureFocus::KeyOrBar,
            TAP_TEXT,
            TAP_OTHER,
        ] {
            let plan = field_focus_plan(Some(before), Some(after), gesture, true);
            assert_ne!(
                plan,
                FieldFocusPlan::Keep,
                "{before:?}->{after:?} {gesture:?}"
            );
            assert!(
                matches!(plan, FieldFocusPlan::Focus | FieldFocusPlan::Release),
                "{before:?}->{after:?} {gesture:?} => {plan:?}"
            );
            let closed = field_focus_plan(Some(before), Some(after), gesture, false);
            if matches!(gesture, GestureFocus::None | GestureFocus::Preserve) {
                assert_eq!(closed, FieldFocusPlan::StayClosed, "{gesture:?}");
            }
        }
    }
}

#[test]
fn synced_field_snapshot_debug_redacts_text_digest() {
    let snap = SyncedFieldSnapshot::from_non_secret(
        COMPOSER,
        "yes",
        3,
        "Send",
        true,
        EnterHint::Send,
        true,
        Some(FieldElement::TextArea),
        false,
    )
    .expect("composer produces a non-secret snapshot");
    let rendered = format!("{snap:?}");
    let hex: String = snap
        .text_digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let bytes_repr = format!("{:?}", snap.text_digest);
    assert!(rendered.contains("<text digest>"), "{rendered}");
    assert!(!rendered.contains("yes"), "{rendered}");
    assert!(!rendered.contains(&hex), "{rendered}");
    assert!(!rendered.contains(&hex[..8]), "{rendered}");
    assert!(!rendered.contains(&bytes_repr), "{rendered}");
}
