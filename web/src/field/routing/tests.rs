use matrix_rat_engine::engine::{KeyCode, KeyEvent, KeyEventKind, LineKind, SecretKind, TextKind};

use super::{
    BeforeInputAction, FieldKeyAction, HardwareKeyboard, PhoneKeyboard, beforeinput_action,
    beforeinput_action_for, route_field_key, route_field_key_for,
};
use crate::field::tests::{ALT, CTRL, NONE, SHIFT, down};
use crate::keybar::{BarKey, LatchState, ModifierLatch};
use crate::keys::KeyDown;
use crate::viewport::{KeyboardSample, KeyboardTracker, VisualViewportMetrics};

/// The composer's field on a 390x844 phone is told a size of the page, as the shell does it: the
/// page's tracker judges the phone's keyboard, and the real one is asked about with its answer.
fn sized(
    page: &mut KeyboardTracker,
    hw: &mut HardwareKeyboard,
    (width, height): (f64, f64),
    scale: f64,
) {
    page.update(KeyboardSample {
        layout_h: height,
        metrics: VisualViewportMetrics {
            width,
            height,
            offset_top: 0.0,
            offset_left: 0.0,
            scale,
        },
        text_focused: true,
        screen: Some((390.0, 844.0)),
        scroll_y: 0.0,
        at_ms: 0.0,
    });
    hw.follow(page.state());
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

    // When the soft keyboard is visibly open (`visualViewport` shrunk),
    // even a raw digit sent via Android `sendKeyChar` in the composer keeps
    // `hardware = seen && !soft_open == false`, so Enter STILL inserts a new line.
    let mut page = KeyboardTracker::default();
    sized(&mut page, &mut hw, (390.0, 844.0), 1.0);
    sized(&mut page, &mut hw, (390.0, 446.0), 1.0);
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
    sized(&mut page, &mut hw, (390.0, 844.0), 1.0);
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
    sized(&mut page, &mut hw, (390.0, 446.0), 1.0);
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
    sized(&mut page, &mut hw, (390.0, 844.0), 1.0);
    hw.observe_field_keydown(&hw_letter);
    assert!(hw.is_active());
    sized(&mut page, &mut hw, (390.0, 300.0), 1.5);
    assert!(hw.is_active(), "pinch-zoom must not reset active");
    sized(&mut page, &mut hw, (844.0, 390.0), 1.0);
    assert!(hw.is_active(), "orientation change must not reset active");
    // Staying shrunk at the new orientation does not re-trigger, only a new shrink.
    sized(&mut page, &mut hw, (844.0, 220.0), 1.0);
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
