use matrix_rat_engine::engine::{InputEvent, KeyCode, KeyEvent, ShellCommand, TextKind};

use super::{CompositionGuard, PendingCompositionRead, cancels_composition, is_desktop_safari_ua};
use crate::field::tests::{ALT, NONE, down};
use crate::field::{
    FieldKeyAction, FieldTarget, GestureFocus, HardwareKeyboard, route_field_key_guarded,
    should_blur_after_gesture, should_focus_after_gesture,
};
use crate::keybar::{LatchState, ModifierLatch};
use crate::keys::KeyDown;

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
