use matrix_rat_engine::engine::{LineKind, SecretKind, TextKind};

use super::{
    FieldFocusPlan, GestureFocus, field_focus_plan, should_blur_after_gesture,
    should_focus_after_gesture,
};
use crate::field::tests::{COMPOSER, TAP_TEXT};
use crate::field::{FieldTarget, caret_for_value_sync};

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
    // Out of the palette back to the message box, across #field-line -> #field-text: where the
    // user writes ("Line break"), it gets the focus within the gesture and the keyboard stays.
    // Where not (a room was opened, or the palette cancelled over a closed keyboard), it goes.
    let writing = FieldTarget {
        auto_focus: true,
        ..composer_on
    };
    for gesture in [tap_other, GestureFocus::KeyOrBar, GestureFocus::Preserve] {
        for (box_, plan) in [
            (writing, FieldFocusPlan::Focus),
            (composer_on, FieldFocusPlan::Release),
        ] {
            assert_eq!(
                field_focus_plan(Some(palette), Some(box_), gesture, true),
                plan,
                "{gesture:?}"
            );
        }
    }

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

    // Only the message box keeps the focus at a real keyboard: where a filter is passive, letters
    // are keys of the room list.
    for passive in [filter_passive, info_filter] {
        assert_eq!(passive.at_real_keyboard(), passive);
    }
    assert!(composer.at_real_keyboard().auto_focus);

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

const ROOM_FILTER: FieldTarget = FieldTarget {
    kind: TextKind::Line(LineKind::Search),
    label: "Filter rooms",
    focused: true,
    auto_focus: false,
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
            // The user's own way there keeps the keyboard open. (To the message box, below the
            // window, if the user was writing there.)
            let wanted = FieldTarget {
                auto_focus: true,
                ..after
            };
            for gesture in [GestureFocus::Preserve, GestureFocus::KeyOrBar] {
                assert!(
                    field_focus_plan(Some(before), Some(wanted), gesture, true).ends_focused(),
                    "{} to {}",
                    before.label,
                    after.label
                );
            }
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
