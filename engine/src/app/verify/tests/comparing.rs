//! A verification from its request to its end: both devices show the same emoji, and what they say of
//! it afterwards is true.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::{
    click, compare, connected, drain, find, key, pause, redraw, stop_typing, unverified, update,
    wait_guard, without_keys,
};
use crate::action::Action;
use crate::app::App;
use crate::app::verify::LEFT_OPEN;
use crate::input::KeyCode;
use crate::matrix::{
    DeviceTrust, MatrixEvent, RecoveryStatus, Security, SetUpOutcome, VerifyStage, VerifyUpdate,
};
use crate::modal::Modal;
use crate::verify::{Button, VerifyPopup};

#[test]
fn incoming_request_full_flow_by_keyboard() {
    let (mut app, mut terminal, mut commands) = connected();
    stop_typing(&mut app);
    app.on_matrix(update(1, VerifyStage::Requested));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Phone (ABCDEFGH)");
    find(&screen, "Accept");
    // Right after it appeared, Enter counts for nothing; later it presses the
    // focused button, which is Decline unless the user picks Accept.
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());
    assert!(matches!(app.modal, Some(Modal::Verify(_))));
    wait_guard(&mut app);
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(drain(&mut commands), ["Verification(Answer(1, Accept))"]);
    app.on_matrix(update(1, VerifyStage::Starting));
    app.on_matrix(update(1, compare()));
    let screen = redraw(&mut app, &mut terminal);
    for name in [
        "Dog",
        "Unicorn",
        "Elephant",
        "They match",
        "They don't match",
    ] {
        find(&screen, name);
    }
    // The emoji columns line up: every name starts in the same column as its emoji.
    let (dog, dog_row) = find(&screen, "Dog");
    let (unicorn, _) = find(&screen, "Unicorn");
    let (dog_emoji, emoji_row) = find(&screen, "🐶");
    assert_eq!(emoji_row + 1, dog_row);
    assert!(dog.abs_diff(dog_emoji) <= 2);
    assert!(unicorn > dog);
    // The answers have just appeared: a quick Enter does nothing.
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());
    wait_guard(&mut app);
    // The focus starts on "They don't match"; Space never answers.
    app.on_event(key(KeyCode::BackTab));
    app.on_event(key(KeyCode::Char(' ')));
    assert!(drain(&mut commands).is_empty());
    // Nor does an Enter right after it.
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());
    wait_guard(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(drain(&mut commands), ["Verification(Answer(1, Match))"]);
    app.on_matrix(update(1, VerifyStage::Confirmed));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Waiting for");
    app.on_matrix(update(1, VerifyStage::Saving));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "confirm this one…");
    find(&screen, "Keep the app open there");
    app.on_matrix(update(1, VerifyStage::Done));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "verified");
    // Enter closes a finished verification at once, without sending anything.
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert!(app.verify.flow.is_none());
    assert!(drain(&mut commands).is_empty());
}

/// The popup may be closed while the signature is on its way: that takes nothing
/// back, and the end is told all the same.
#[test]
fn closing_while_it_is_stored_cancels_nothing() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(update(1, VerifyStage::Requested));
    app.on_matrix(update(1, VerifyStage::Saving));
    redraw(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert!(drain(&mut commands).is_empty());
    app.on_matrix(update(1, VerifyStage::Done));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Verified: this device is now trusted");
}

/// The emoji matched, and the other device has not signed this one: it is not verified, and
/// so say the popup, the status line and the note, until it has.
#[test]
fn a_device_the_other_one_has_not_signed_is_not_shown_as_verified() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.on_matrix(update(1, compare()));
    app.on_matrix(update(1, VerifyStage::Saving));
    let good = ["✓", "now verified", "unlocks shortly", "now trusted"];
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Waiting for your device");
    for good in good {
        assert!(!screen.contains(good), "{good}: {screen}");
    }
    app.on_matrix(update(1, VerifyStage::Unsigned));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Not verified yet");
    for good in good {
        assert!(!screen.contains(good), "{good}: {screen}");
    }
    assert!(app.verify.active().is_none() && app.verify.done_at.is_none());
    // The way out is there, and leads to a new request.
    wait_guard(&mut app);
    app.on_event(key(KeyCode::BackTab));
    app.on_event(key(KeyCode::BackTab));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(drain(&mut commands), ["Verification(Request)"]);

    // The signature comes late: the same window says so.
    app.on_matrix(update(2, compare()));
    app.on_matrix(update(2, VerifyStage::Unsigned));
    app.on_matrix(update(2, VerifyStage::Done));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "✓ This device is now verified");
    assert!(app.verify.done_at.is_some());
}

/// The signature comes after all, or the recovery key helped: an open window says so, and
/// without one there is one note, whether the worker or the status is first. Much later
/// there is only the status.
#[test]
fn a_device_that_is_verified_late_is_said_to_be_once() {
    let done = || update(1, VerifyStage::Done);
    let status = || MatrixEvent::Security(without_keys());
    let orders: [&[fn() -> MatrixEvent]; 3] = [&[done, status], &[status, done], &[status]];
    for open in [true, false] {
        for (n, order) in orders.iter().enumerate() {
            let (mut app, mut terminal, _commands) = connected();
            app.on_matrix(MatrixEvent::Security(unverified()));
            app.on_matrix(update(1, compare()));
            app.on_matrix(update(1, VerifyStage::Unsigned));
            if !open {
                pause(&mut app);
                app.verify_button(Button::Close);
                assert!(app.modal.is_none());
            }
            let mut notes = Vec::new();
            for event in *order {
                app.toast = None;
                app.on_matrix(event());
                notes.extend(app.toast.take().map(|(text, _)| text));
            }
            if open {
                assert!(notes.is_empty(), "{n}: {notes:?}");
                let screen = redraw(&mut app, &mut terminal);
                find(&screen, "✓ This device is now verified");
                assert!(app.verify.done_at.is_some());
            } else {
                assert_eq!(notes, ["This device is now verified"], "{n}");
            }
        }
    }
}

/// Where the window was never there, the note about its end is the first word of it. That
/// the identity was replaced since is for the status to say, too.
#[test]
fn a_device_that_is_not_signed_is_said_to_be_once() {
    let (mut app, mut terminal, _commands) = connected();
    app.on_matrix(MatrixEvent::Security(unverified()));
    let mut note = |stage| {
        app.toast = None;
        app.on_matrix(update(1, stage));
        app.toast.take().map(|(text, _)| text)
    };
    assert_eq!(
        note(VerifyStage::Unsigned).as_deref(),
        Some("Not verified yet: “Phone (ABCDEFGH)” has not confirmed this device")
    );
    assert_eq!(note(VerifyStage::Unconfirmed), None);
    // In its window it shows.
    app.on_matrix(update(2, compare()));
    app.on_matrix(update(2, VerifyStage::Unsigned));
    app.on_matrix(update(2, VerifyStage::Unconfirmed));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "that did not confirm your account's");
    assert!(!screen.contains("Not verified yet"), "{screen}");
}

/// The comparison went well, but the other device is not verified itself (or the
/// identity is new): this device is where it was, and so say the popup, the status line
/// and the note.
#[test]
fn a_comparison_that_confirmed_nothing_is_not_shown_as_a_success() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.on_matrix(update(1, compare()));
    app.on_matrix(update(1, VerifyStage::Unconfirmed));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "that did not confirm your account's");
    for good in ["✓", "now verified", "unlocks shortly"] {
        assert!(!screen.contains(good), "{good}: {screen}");
    }
    // It is over: no keys are awaited, and there are the ways to verify it after all.
    assert!(app.verify.active().is_none() && app.verify.done_at.is_none());
    wait_guard(&mut app);
    app.on_event(key(KeyCode::BackTab));
    app.on_event(key(KeyCode::BackTab));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(drain(&mut commands), ["Verification(Request)"]);
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "unverified device");

    // With the popup closed, a note says the same.
    let note = |app: &App| app.toast.as_ref().map(|(text, _)| text.clone());
    app.on_matrix(update(2, VerifyStage::Unconfirmed));
    assert_eq!(
        note(&app).as_deref(),
        Some("The comparison did not confirm your account's identity")
    );
    // The other device is what it was about.
    let MatrixEvent::Verification(mut other) = update(3, VerifyStage::Unconfirmed) else {
        unreachable!();
    };
    other.this_device = false;
    app.on_matrix(MatrixEvent::Verification(other));
    assert_eq!(
        note(&app).as_deref(),
        Some("Your device “Phone (ABCDEFGH)” is not verified: verify it again")
    );
}

/// The store was slow: the end said that nothing was confirmed, and now it is after all.
/// The popup does not contradict the status.
#[test]
fn an_end_that_the_store_confirms_later_is_put_right() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.on_matrix(update(1, compare()));
    app.on_matrix(update(1, VerifyStage::Unconfirmed));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "did not confirm");
    // Any other news of this device changes nothing.
    app.on_matrix(MatrixEvent::Security(Security {
        devices: 3,
        ..unverified()
    }));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "did not confirm");
    app.on_matrix(MatrixEvent::Security(without_keys()));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "✓ This device is now verified.");
    assert!(!screen.contains("did not confirm"), "{screen}");
    // As after any verification, the keys have a moment to come.
    assert!(!screen.contains("signing keys did not come"), "{screen}");
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none() && drain(&mut commands).is_empty());

    // Another device was to be verified: that is not what the status is about.
    let MatrixEvent::Verification(mut other) = update(2, VerifyStage::Unconfirmed) else {
        unreachable!();
    };
    other.this_device = false;
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.modal = Some(Modal::Verify(VerifyPopup::flow()));
    app.on_matrix(MatrixEvent::Verification(other));
    app.on_matrix(MatrixEvent::Security(without_keys()));
    let stage = app.verify.flow.as_ref().map(|flow| &flow.stage);
    assert_eq!(stage, Some(&VerifyStage::Unconfirmed));
}

#[test]
fn they_match_needs_every_emoji_on_screen() {
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(update(1, compare()));
    // Too short a window: the comparison cannot be shown in full.
    let mut short = Terminal::new(TestBackend::new(100, 14)).unwrap();
    let screen = redraw(&mut app, &mut short);
    find(&screen, "too small");
    assert!(!screen.contains("They match"), "{screen}");
    assert!(!screen.contains("Elephant"), "{screen}");
    wait_guard(&mut app);
    app.perform(Action::Verify(Button::Match));
    assert!(drain(&mut commands).is_empty());
    // Too narrow for the popup at all: the same.
    let mut narrow = Terminal::new(TestBackend::new(20, 40)).unwrap();
    let screen = redraw(&mut app, &mut narrow);
    assert!(!screen.contains("They match"), "{screen}");
    wait_guard(&mut app);
    app.perform(Action::Verify(Button::Match));
    assert!(drain(&mut commands).is_empty());
    // Big enough: the answers appear, after the guard time.
    let mut big = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let screen = redraw(&mut app, &mut big);
    find(&screen, "They match");
    app.perform(Action::Verify(Button::Match));
    assert!(drain(&mut commands).is_empty());
    wait_guard(&mut app);
    app.perform(Action::Verify(Button::Match));
    assert_eq!(drain(&mut commands), ["Verification(Answer(1, Match))"]);
    // Shrunk again: gone again.
    let screen = redraw(&mut app, &mut short);
    assert!(!screen.contains("They match"), "{screen}");
}

#[test]
fn esc_leaves_a_request_to_other_devices_and_later_updates_are_ignored() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(update(4, VerifyStage::Requested));
    redraw(&mut app, &mut terminal);
    // Esc needs no guard: it answers nothing.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(drain(&mut commands), ["Verification(Answer(4, Leave))"]);
    assert!(app.modal.is_none());
    let toast = app.toast.take().map(|(text, _)| text);
    assert_eq!(toast.as_deref(), Some(LEFT_OPEN));
    app.on_matrix(update(
        4,
        VerifyStage::Cancelled {
            reason: "You cancelled the verification".into(),
        },
    ));
    assert!(app.modal.is_none());
    assert!(app.toast.is_none());
    // Esc during the comparison cancels it on the other side as well.
    app.on_matrix(update(5, compare()));
    app.after_a_pause();
    app.on_event(key(KeyCode::Esc));
    assert_eq!(drain(&mut commands), ["Verification(Answer(5, Cancel))"]);
}

/// The button is the user's word: the other side is told.
#[test]
fn decline_says_no_for_all_devices() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(update(4, VerifyStage::Requested));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Esc close");
    wait_guard(&mut app);
    let (col, row) = find(&screen, "Decline");
    app.on_event(click(col + 2, row));
    assert_eq!(drain(&mut commands), ["Verification(Answer(4, Cancel))"]);
    assert!(app.modal.is_none() && app.toast.is_none());
}

#[test]
fn buttons_work_by_mouse_after_the_guard_time() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(update(2, compare()));
    let screen = redraw(&mut app, &mut terminal);
    let (col, row) = find(&screen, "They don't match");
    // A click meant for what was there a moment ago does not count.
    app.on_event(click(col + 2, row));
    assert!(drain(&mut commands).is_empty());
    wait_guard(&mut app);
    app.on_event(click(col + 2, row));
    assert_eq!(drain(&mut commands), ["Verification(Answer(2, Mismatch))"]);
    app.on_matrix(update(
        2,
        VerifyStage::Cancelled {
            reason: "The emoji did not match".into(),
        },
    ));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "The emoji did not match");
    let (col, row) = find(&screen, "Close");
    app.on_event(click(col + 1, row));
    assert!(app.modal.is_none());
    // Clicks beside the popup do not dismiss a running verification.
    app.on_matrix(update(3, VerifyStage::Waiting));
    redraw(&mut app, &mut terminal);
    app.on_event(click(1, 1));
    assert!(matches!(app.modal, Some(Modal::Verify(_))));
}

#[test]
fn status_hint_starts_verification() {
    let (mut app, mut terminal, mut commands) = connected();
    let screen = redraw(&mut app, &mut terminal);
    assert!(!screen.contains("unverified"));
    app.on_matrix(MatrixEvent::Security(unverified()));
    let screen = redraw(&mut app, &mut terminal);
    let (col, row) = find(&screen, "unverified device");
    app.on_event(click(col + 3, row));
    assert_eq!(drain(&mut commands), ["Verification(Request)"]);
    app.on_matrix(update(1, VerifyStage::Waiting));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Waiting for");
    // The other side answers and verification succeeds: the hint goes away.
    app.on_matrix(update(1, compare()));
    app.on_matrix(update(1, VerifyStage::Done));
    app.on_matrix(MatrixEvent::Security(Security {
        device: DeviceTrust::Verified,
        recovery: RecoveryStatus::Ready,
        ..unverified()
    }));
    app.on_event(key(KeyCode::Enter));
    let screen = redraw(&mut app, &mut terminal);
    assert!(!screen.contains("unverified"), "{screen}");
    assert!(app.modal.is_none());
}

#[test]
fn start_verification_picks_what_fits() {
    let (mut app, mut terminal, mut commands) = connected();
    // Without another device to ask, the recovery key is the way.
    app.on_matrix(MatrixEvent::Security(Security {
        other_devices: false,
        ..unverified()
    }));
    app.perform(Action::StartVerification);
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    assert!(drain(&mut commands).is_empty());
    app.modal = None;
    // Neither a device nor a recovery key: explain, do not ask nobody.
    app.on_matrix(MatrixEvent::Security(Security {
        other_devices: false,
        recovery: RecoveryStatus::NotSetUp,
        ..unverified()
    }));
    assert_eq!(
        app.setting_value(crate::modal::Setting::Encryption),
        "not verified, Enter for details"
    );
    app.perform(Action::StartVerification);
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "No other device of yours can vouch");
    assert!(drain(&mut commands).is_empty());
    app.on_event(key(KeyCode::Esc));
    // Verified already: nothing to do but show the status.
    app.on_matrix(MatrixEvent::Security(Security {
        device: DeviceTrust::Verified,
        signing_keys: true,
        master_key: true,
        backup: crate::matrix::BackupStatus::Enabled,
        ..unverified()
    }));
    app.perform(Action::StartVerification);
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "this device can verify others");
    find(&screen, "Key backup");
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert!(drain(&mut commands).is_empty());
}

#[test]
fn asking_again_keeps_the_same_verification() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.perform(Action::StartVerification);
    assert_eq!(drain(&mut commands), ["Verification(Request)"]);
    app.on_matrix(update(1, VerifyStage::Waiting));
    let screen = redraw(&mut app, &mut terminal);
    let (col, row) = find(&screen, "Ask again");
    wait_guard(&mut app);
    app.on_event(click(col + 2, row));
    assert_eq!(drain(&mut commands), ["Verification(Answer(1, Retry))"]);
    assert!(matches!(app.modal, Some(Modal::Verify(_))));
    app.on_matrix(update(1, compare()));
    // Anything from an older verification that arrives late changes nothing.
    app.on_matrix(update(2, VerifyStage::Waiting));
    app.on_matrix(update(1, VerifyStage::Done));
    let flow = app.verify.flow.as_ref().unwrap();
    assert_eq!(flow.flow, 2);
}

/// Another person is waited for by name, first for them to join the chat: there is
/// nothing to ask again before that, and no device of one's own to look at.
#[test]
fn a_person_is_waited_for_by_name() {
    let (mut app, mut terminal, mut commands) = connected();
    let bob = |stage| {
        MatrixEvent::Verification(VerifyUpdate {
            flow: 1,
            peer: "@bob:example.org".into(),
            own: false,
            one_device: false,
            this_device: false,
            peer_verified: false,
            stage,
        })
    };
    app.modal = Some(Modal::Verify(VerifyPopup::flow()));
    app.on_matrix(bob(VerifyStage::Invited));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Waiting for @bob:example.org to accept");
    find(&screen, "invitation");
    find(&screen, "Cancel");
    assert!(!screen.contains("Ask again"), "{screen}");
    assert!(!screen.contains("your other devices"), "{screen}");

    app.on_matrix(bob(VerifyStage::Waiting));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Waiting for @bob:example.org to accept");
    find(&screen, "Ask again");
    assert!(!screen.contains("invitation"), "{screen}");
    assert!(!screen.contains("your other devices"), "{screen}");
    assert!(drain(&mut commands).is_empty());
}

#[test]
fn news_from_an_ended_session_is_dropped() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(unverified()));
    // Logging out: what the old session still had queued must not come back.
    app.reset_session();
    app.on_matrix(update(1, VerifyStage::Requested));
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.on_matrix(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done));
    assert!(app.modal.is_none());
    assert!(app.verify.flow.is_none());
    assert!(app.verify.security.is_none());
    assert!(app.toast.is_none());
    let screen = redraw(&mut app, &mut terminal);
    assert!(!screen.contains("verification"), "{screen}");
    // The next login brings news again.
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(update(1, VerifyStage::Requested));
    assert!(app.verify.flow.is_some());
    drain(&mut commands);
}
