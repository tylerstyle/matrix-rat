//! Somebody asks to be verified while this device cannot do it yet: it is not verified itself, or its
//! keys have not come.

use super::{
    asked_by_a_person, compare, connected, drain, find, key, redraw, unverified, update,
    wait_guard, without_keys,
};
use crate::action::Action;
use crate::input::KeyCode;
use crate::matrix::{MatrixEvent, Security, VerifyStage};
use crate::modal::Modal;
use crate::time::Instant;
use crate::verify::{Button, KEYS_GRACE};

/// The keys had their time while a person's request was open, and did not come: the popup
/// changes at that moment, on the screen too, and a key meant for "Accept" accepts nothing.
#[test]
fn a_request_that_is_refused_once_the_keys_are_overdue_says_so_at_once() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.on_matrix(update(1, VerifyStage::Done));
    app.on_matrix(MatrixEvent::Security(without_keys()));
    let MatrixEvent::Verification(mut asked) = asked_by_a_person() else {
        unreachable!();
    };
    asked.flow = 2;
    app.on_matrix(MatrixEvent::Verification(asked));
    app.perform(Action::Verify(Button::Show));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, " Accept ");
    wait_guard(&mut app);
    app.on_event(key(KeyCode::Left));
    app.on_tick();
    app.dirty = false;
    app.on_tick();
    assert!(!app.dirty, "nothing is new yet");

    app.verify.done_at = Instant::now().checked_sub(KEYS_GRACE);
    app.on_tick();
    assert!(app.dirty, "the popup is drawn again");
    assert!(matches!(&app.modal, Some(Modal::Verify(popup)) if !popup.armed()));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "lacks your signing keys");
    // That is once.
    app.dirty = false;
    app.on_tick();
    assert!(!app.dirty);
    drain(&mut commands);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(drain(&mut commands), ["Verification(Answer(2, Leave))"]);
}

/// This device stops being verified while the emoji of a person are compared: that they
/// match would verify nobody any more, and is not sent.
#[test]
fn a_match_counts_only_while_this_device_can_verify_people() {
    let (mut app, _terminal, mut commands) = connected();
    let ready = Security {
        signing_keys: true,
        ..without_keys()
    };
    app.on_matrix(MatrixEvent::Security(ready));
    let MatrixEvent::Verification(mut comparing) = asked_by_a_person() else {
        unreachable!();
    };
    comparing.stage = compare();
    app.on_matrix(MatrixEvent::Verification(comparing));
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.verify_button_for_test(Button::Match);
    assert!(drain(&mut commands).is_empty());
    let said = app.toast.as_ref().map(|(text, _)| text.as_str());
    assert_eq!(said, Some(crate::matrix::THIS_DEVICE_FIRST));
    app.on_matrix(MatrixEvent::Security(ready));
    app.verify_button_for_test(Button::Match);
    assert_eq!(drain(&mut commands), ["Verification(Answer(1, Match))"]);
}

/// This device was verified a moment ago and now verifies another one of the user's: its
/// own keys still have their time to come.
#[test]
fn verifying_another_device_does_not_end_the_wait_for_the_keys() {
    let (mut app, _terminal, _commands) = connected();
    app.on_matrix(update(1, VerifyStage::Done));
    app.on_matrix(MatrixEvent::Security(without_keys()));
    let MatrixEvent::Verification(mut other) = update(2, VerifyStage::Requested) else {
        unreachable!();
    };
    other.this_device = false;
    app.on_matrix(MatrixEvent::Verification(other.clone()));
    other.stage = VerifyStage::Cancelled {
        reason: "over".into(),
    };
    app.on_matrix(MatrixEvent::Verification(other));
    assert!(!app.verify.keys_missing(Instant::now()));
    // One of this device itself does: it begins anew.
    app.on_matrix(update(3, VerifyStage::Requested));
    assert!(app.verify.done_at.is_none());
}

/// Someone asked before it was known that this device is not verified: their request is
/// not accepted then, and the user is told what to do first.
#[test]
fn a_request_of_a_person_waits_until_this_device_is_verified() {
    let (mut app, mut terminal, mut commands) = connected();
    let MatrixEvent::Verification(mut asked) = update(1, VerifyStage::Requested) else {
        unreachable!();
    };
    asked.own = false;
    asked.this_device = false;
    app.on_matrix(MatrixEvent::Verification(asked.clone()));
    app.perform(Action::Verify(Button::Show));
    redraw(&mut app, &mut terminal);
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.verify_button_for_test(Button::Accept);
    assert!(drain(&mut commands).is_empty());
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some(crate::matrix::THIS_DEVICE_FIRST)
    );
    // A device of one's own is what verifies this one: that goes through.
    asked.flow = 2;
    asked.own = true;
    asked.this_device = true;
    app.on_matrix(MatrixEvent::Verification(asked));
    app.verify_button_for_test(Button::Accept);
    assert_eq!(drain(&mut commands).len(), 1);
}

/// The same where this device is verified, but has no keys to verify somebody with. A
/// comparison would end with that.
#[test]
fn a_request_of_a_person_waits_until_this_device_has_the_signing_keys() {
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(without_keys()));
    app.on_matrix(asked_by_a_person());
    app.perform(Action::Verify(Button::Show));
    app.verify_button_for_test(Button::Accept);
    assert!(drain(&mut commands).is_empty());
    let said = app.toast.as_ref().map(|(text, _)| text.as_str());
    assert!(
        said.is_some_and(|said| said.contains("lacks your signing keys")),
        "{said:?}"
    );
    app.on_matrix(MatrixEvent::Security(Security {
        signing_keys: true,
        ..without_keys()
    }));
    app.verify_button_for_test(Button::Accept);
    assert_eq!(drain(&mut commands).len(), 1);
}

/// Their request is only put away then, with the button and with Esc: to decline it would
/// end it for the user's other devices, too. Nor is it in the way of verifying this one.
#[test]
fn a_request_that_cannot_be_answered_here_is_not_declined() {
    for by_key in [KeyCode::Esc, KeyCode::Enter] {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(asked_by_a_person());
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.perform(Action::Verify(Button::Show));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, " Close ");
        find(&screen, "cannot verify other people");
        for no in [" Accept ", "Decline", "decline"] {
            assert!(!screen.contains(no), "{no}: {screen}");
        }
        app.on_event(key(by_key));
        assert!(app.modal.is_none() && app.verify.active().is_none());
        assert_eq!(drain(&mut commands), ["Verification(Answer(1, Leave))"]);
        app.perform(Action::StartVerification);
        assert_eq!(drain(&mut commands), ["Verification(Request)"]);
    }
}

/// This device is verified while their request is open: the answers appear, and a key that
/// was meant for Close counts for nothing in that moment.
#[test]
fn a_request_can_be_answered_once_this_device_is_verified() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(asked_by_a_person());
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.perform(Action::Verify(Button::Show));
    wait_guard(&mut app);
    app.on_matrix(MatrixEvent::Security(Security {
        signing_keys: true,
        ..without_keys()
    }));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, " Accept ");
    find(&screen, " Decline ");
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty() && app.modal.is_some());
}
