//! The user's identity was replaced, on another device or by somebody else: the user is told before
//! anything is verified against the new one.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::{
    connected, drain, find, key, redraw, set_up_popup, stop_typing, unverified, update, wait_guard,
    words,
};
use crate::action::Action;
use crate::input::{InputEvent, KeyCode, KeyModifiers, MouseEvent, MouseEventKind};
use crate::matrix::{
    DeviceTrust, Identity, MatrixEvent, RecoveryStatus, Security, SetUpOutcome, SyncStatus,
    VerifyStage,
};
use crate::modal::{Modal, RecoveryForm};
use crate::verify::{Button, PopupKind};

/// The status line says that the identity was replaced; asked about it, the app explains
/// before anything is verified, and the ways to do that are there.
#[test]
fn a_replaced_identity_is_explained_before_anything_is_verified() {
    let (mut app, mut terminal, mut commands) = connected();
    let security = |replaced, device| Security {
        replaced,
        device,
        ..unverified()
    };
    app.on_matrix(MatrixEvent::Security(security(
        true,
        DeviceTrust::Unverified,
    )));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "⚠ identity replaced");
    app.perform(Action::StartVerification);
    assert!(drain(&mut commands).is_empty());
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "If you neither reset it nor");
    find(&screen, "If it was you");
    wait_guard(&mut app);
    app.on_event(key(KeyCode::BackTab));
    app.on_event(key(KeyCode::BackTab));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(drain(&mut commands), ["Verification(Request)"]);
    // Another device asks meanwhile: the same goes for that.
    app.on_matrix(update(1, VerifyStage::Requested));
    app.perform(Action::Verify(Button::Show));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Accept only if that was you");
    // Verified elsewhere while the explanation is open: it makes way for the status.
    app.on_matrix(update(
        1,
        VerifyStage::Cancelled {
            reason: "over".into(),
        },
    ));
    app.modal = None;
    app.perform(Action::StartVerification);
    assert!(matches!(
        &app.modal,
        Some(Modal::Verify(popup)) if popup.kind == PopupKind::Replaced
    ));
    app.on_matrix(MatrixEvent::Security(security(
        false,
        DeviceTrust::Verified,
    )));
    assert!(matches!(
        &app.modal,
        Some(Modal::Verify(popup)) if popup.kind == PopupKind::Status
    ));
}

/// Nor is the recovery key asked for by itself then: the one the user has may belong to the
/// identity before. Not after this device is verified again either, for the word from before.
#[test]
fn a_replaced_identity_does_not_ask_for_the_recovery_key_by_itself() {
    let needs_key = || MatrixEvent::Recovery(RecoveryStatus::NeedsKey);
    let security = |replaced| {
        MatrixEvent::Security(Security {
            replaced,
            recovery: RecoveryStatus::NeedsKey,
            ..unverified()
        })
    };
    for told_first in [true, false] {
        let (mut app, _terminal, _commands) = connected();
        // A half written message: the question would wait for the pause.
        app.on_event(key(KeyCode::Char('h')));
        let mut news = [security(true), needs_key()];
        if !told_first {
            news.reverse();
        }
        for event in news {
            app.on_matrix(event);
        }
        stop_typing(&mut app);
        app.on_tick();
        assert!(app.modal.is_none(), "{told_first}: {:?}", app.modal);
        app.on_matrix(security(false));
        app.on_tick();
        assert!(app.modal.is_none(), "{told_first}: {:?}", app.modal);
    }
    // A device that lacks the key for another reason is asked as ever.
    let (mut app, _terminal, _commands) = connected();
    app.on_matrix(security(false));
    app.on_matrix(needs_key());
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
}

/// Opened by hand there, it does not take this device for a new one, and says which of two
/// keys it is about.
#[test]
fn after_a_replaced_identity_the_newer_recovery_key_is_asked_for() {
    for replaced in [true, false] {
        for width in [36, 41, 100] {
            let (mut app, _terminal, _commands) = connected();
            app.on_matrix(MatrixEvent::Security(Security {
                replaced,
                ..unverified()
            }));
            app.open_modal(Modal::Recovery(RecoveryForm::default()));
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            let said = words(&redraw(&mut app, &mut terminal));
            assert_eq!(
                !said.contains("This is a new device"),
                replaced,
                "{width}: {said}"
            );
            let newer = said.contains("the one from before does not fit any more");
            assert_eq!(newer, replaced, "{width}: {said}");
        }
    }
}

/// Where the window is too low for all of it, what matters most is still there.
#[test]
fn a_low_window_keeps_the_warning_about_a_replaced_identity() {
    let (mut app, _terminal, _commands) = connected();
    app.on_matrix(MatrixEvent::Security(Security {
        replaced: true,
        ..unverified()
    }));
    app.perform(Action::StartVerification);
    for (width, height, words) in [
        (80, 14, ["someone else may have", "change your password"]),
        (41, 20, ["else may have access", "your password"]),
    ] {
        let mut low = Terminal::new(TestBackend::new(width, height)).unwrap();
        let screen = redraw(&mut app, &mut low);
        for word in words {
            find(&screen, word);
        }
    }
}

/// While it is not known how this device stands, no other device is asked to verify it: the
/// status says so, and shows the answer when it comes.
#[test]
fn nothing_is_asked_of_other_devices_while_the_status_is_not_known() {
    for (identity, device) in [
        (Identity::Unknown, DeviceTrust::Unknown),
        (Identity::Unknown, DeviceTrust::Unverified),
        (Identity::Present, DeviceTrust::Unknown),
    ] {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(Security {
            identity,
            device,
            other_devices: true,
            ..Security::default()
        }));
        drain(&mut commands);
        app.perform(Action::StartVerification);
        assert_eq!(drain(&mut commands), Vec::<String>::new());
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "checking…");
        assert!(words(&screen).contains(
            "Your server has not said yet how your encryption stands. \
             matrix-rat asks again by itself."
        ));
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Offline));
        assert!(words(&redraw(&mut app, &mut terminal)).contains(
            "The server could not be reached, so how your encryption stands is not known. \
             matrix-rat asks again by itself."
        ));
        app.on_matrix(MatrixEvent::Sync(SyncStatus::Synced));
        app.on_matrix(MatrixEvent::Security(unverified()));
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "not verified");
        assert!(!screen.contains("has not said yet"), "{screen}");
    }
}

/// The warning, whole, in every small window, and the rest within reach: the words scroll,
/// and the footer says so. Where there is room for all of it, nothing does.
#[test]
fn a_small_window_shows_the_whole_warning_and_scrolls_to_the_rest() {
    let (mut app, _terminal, _commands) = connected();
    app.on_matrix(MatrixEvent::Security(Security {
        replaced: true,
        ..unverified()
    }));
    for (width, height, scrolls) in [
        (80, 24, false),
        (80, 12, false),
        (80, 10, true),
        (41, 14, true),
        (36, 24, false),
    ] {
        app.modal = None;
        app.perform(Action::StartVerification);
        let mut small = Terminal::new(TestBackend::new(width, height)).unwrap();
        let screen = redraw(&mut app, &mut small);
        let [_, warning, after] =
            crate::verify::replaced(&[Button::VerifyAgain, Button::RecoveryKey, Button::Close]);
        assert!(
            words(&screen).contains(warning),
            "{width}x{height}: {screen}"
        );
        find(&screen, " Close ");
        find(&screen, "Esc close");
        assert_eq!(screen.contains("↑↓ scroll"), scrolls, "{screen}");
        let end = "the people you had verified.";
        assert!(after.ends_with(end));
        assert_eq!(!words(&screen).contains(end), scrolls, "{screen}");
        if !scrolls {
            continue;
        }
        for _ in 0..30 {
            app.on_event(key(KeyCode::Down));
        }
        let screen = redraw(&mut app, &mut small);
        assert!(words(&screen).contains(end), "{width}x{height}: {screen}");
        find(&screen, " Close ");
        // No further than its end: one step back is seen at once.
        app.on_event(key(KeyCode::Up));
        assert_ne!(redraw(&mut app, &mut small), screen);
        let (column, row) = find(&screen, " Close ");
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(redraw(&mut app, &mut small), screen, "with the wheel");
    }
}

/// While the password is typed, the arrows go on to the buttons as always: the page keys
/// scroll, and that is what the footer says.
#[test]
fn beside_the_password_the_page_keys_scroll() {
    let (mut app, _terminal, _commands) = connected();
    app.on_matrix(MatrixEvent::Security(Security {
        identity: Identity::Missing,
        ..unverified()
    }));
    app.perform(Action::StartVerification);
    app.on_matrix(MatrixEvent::CrossSigningSetUp(
        SetUpOutcome::NeedsPassword { rejected: false },
    ));
    let mut small = Terminal::new(TestBackend::new(41, 14)).unwrap();
    let first = redraw(&mut app, &mut small);
    find(&first, "PgUp/PgDn scroll");
    find(&first, " Password ");
    app.on_event(key(KeyCode::PageDown));
    app.on_event(key(KeyCode::Char('x')));
    let screen = redraw(&mut app, &mut small);
    assert!(set_up_popup(&app).scroll > 0, "{screen}");
    assert_eq!(set_up_popup(&app).password.as_deref(), Some("x"));
    app.on_event(key(KeyCode::Down));
    assert!(!set_up_popup(&app).field_focused);
    find(&redraw(&mut app, &mut small), "↑↓ scroll");
}
