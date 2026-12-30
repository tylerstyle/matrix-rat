//! A request opens a window, and the user may be in the middle of something else: it waits for whoever
//! types, and closes nothing with a secret in it.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::{
    Commands, asked_by_a_person, click, compare, connected, drain, find, key, pause, popup_kind,
    redraw, stop_typing, unverified, update, wait_guard, without_keys, words,
};
use crate::action::Action;
use crate::app::App;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::lineedit::LineEdit;
use crate::matrix::{
    DeviceTrust, Identity, MatrixEvent, Recovered, RecoveryStatus, Security, SetUpOutcome,
    VerifyStage,
};
use crate::modal::{Modal, RecoveryForm};
use crate::time::Instant;
use crate::ui;
use crate::verify::{Button, KEYS_HERE, PopupKind, REQUEST_LASTS};

#[test]
fn a_request_does_not_interrupt_typing() {
    let (mut app, mut terminal, mut commands) = connected();
    // The user is typing when the request arrives: no popup takes the keys.
    for c in "hello".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    app.on_matrix(update(1, VerifyStage::Requested));
    assert!(app.modal.is_none());
    app.on_event(key(KeyCode::Char(' ')));
    app.on_event(key(KeyCode::Enter));
    assert!(
        drain(&mut commands)
            .iter()
            .all(|c| !c.contains("Verification"))
    );
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "verification request");
    // Still typing: it keeps waiting.
    app.on_tick();
    assert!(app.modal.is_none());
    // A pause: now it opens, and even so the next keys need the guard time to pass.
    stop_typing(&mut app);
    app.on_tick();
    assert!(matches!(app.modal, Some(Modal::Verify(_))));
    // The ticks start the open room's watch for changed identities, and only that.
    assert!(
        drain(&mut commands)
            .iter()
            .all(|c| c.starts_with("Identity"))
    );
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());
}

#[test]
fn requests_wait_behind_the_login_form() {
    let (mut app, mut terminal, _commands) = connected();
    app.modal = Some(Modal::Login(crate::modal::LoginForm::new(None)));
    app.on_matrix(update(7, VerifyStage::Requested));
    assert!(matches!(app.modal, Some(Modal::Login(_))));
    // Once the form is gone, the status line offers to answer.
    app.modal = None;
    let screen = redraw(&mut app, &mut terminal);
    let (col, row) = find(&screen, "verification request");
    app.on_event(click(col + 2, row));
    assert!(matches!(app.modal, Some(Modal::Verify(_))));
    // It ends while not shown: just a toast.
    app.modal = None;
    app.on_matrix(update(
        7,
        VerifyStage::Cancelled {
            reason: "Timed out".into(),
        },
    ));
    assert!(app.verify.flow.is_none());
    assert!(app.toast.as_ref().unwrap().0.contains("Timed out"));
}

#[test]
fn new_request_replaces_the_recovery_prompt_and_tiny_screens_survive() {
    let (mut app, mut terminal, _commands) = connected();
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    app.on_matrix(update(1, VerifyStage::Requested));
    assert!(matches!(app.modal, Some(Modal::Verify(_))));
    for stage in [VerifyStage::Requested, compare(), VerifyStage::Done] {
        app.on_matrix(update(1, stage));
        for (w, h) in [(1, 1), (10, 4), (25, 7), (40, 12), (61, 5), (200, 3)] {
            let mut small = Terminal::new(TestBackend::new(w, h)).unwrap();
            small.draw(|f| ui::draw(f, &mut app)).unwrap();
        }
    }
    redraw(&mut app, &mut terminal);
    // Recovery done by verifying: a reopened recovery prompt says so.
    app.modal = Some(Modal::Recovery(RecoveryForm::default()));
    app.on_matrix(MatrixEvent::Security(Security {
        device: DeviceTrust::Verified,
        recovery: RecoveryStatus::Ready,
        ..unverified()
    }));
    assert_eq!(popup_kind(&app), Some(PopupKind::KeysHere));
}

/// Types `text`, a key at a time.
fn type_in(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

/// Nothing that was typed or pasted is anywhere but in the window it was meant for: the
/// message box is empty, nothing went out, and no screen shows it.
fn nothing_went_out(app: &App, commands: &mut Commands, screen: &str) {
    assert_eq!(app.composer.text(), "");
    assert_eq!(drain(commands), Vec::<String>::new());
    assert!(
        !screen.contains("staple") && !screen.contains("horse"),
        "{screen}"
    );
}

/// The recovery key is being typed as this device gets its keys after all (the other device
/// sent them late): the window stays, says so, and takes nothing more.
#[test]
fn a_window_with_a_recovery_key_in_it_stays_until_the_user_closes_it() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(without_keys()));
    // From the status line to the window that asks for the key.
    let screen = redraw(&mut app, &mut terminal);
    let (col, row) = find(&screen, "keys missing");
    app.on_event(click(col + 2, row));
    let screen = redraw(&mut app, &mut terminal);
    let (col, row) = find(&screen, " Enter recovery key ");
    wait_guard(&mut app);
    app.on_event(click(col + 2, row));
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    type_in(&mut app, "correct horse ");
    app.on_matrix(MatrixEvent::Security(Security {
        signing_keys: true,
        master_key: true,
        recovery: RecoveryStatus::Ready,
        ..without_keys()
    }));
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::Ready));
    // The rest of it, and the Enter after it.
    type_in(&mut app, "battery staple");
    app.on_event(key(KeyCode::Enter));
    let screen = redraw(&mut app, &mut terminal);
    nothing_went_out(&app, &mut commands, &screen);
    find(&screen, KEYS_HERE);
    // Pasted after a pause, with an Enter of its own.
    pause(&mut app);
    app.on_event(InputEvent::Paste("correct horse battery staple\n".into()));
    app.on_event(key(KeyCode::Enter));
    let screen = redraw(&mut app, &mut terminal);
    nothing_went_out(&app, &mut commands, &screen);
    find(&screen, KEYS_HERE);
    // Read, and closed.
    pause(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none(), "{:?}", app.modal);
    nothing_went_out(&app, &mut commands, "");
}

/// The account password is being typed as another app sets up encryption: the same.
#[test]
fn a_window_with_the_account_password_in_it_stays_until_the_user_closes_it() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(Security {
        identity: Identity::Missing,
        ..unverified()
    }));
    app.perform(Action::StartVerification);
    app.on_matrix(MatrixEvent::CrossSigningSetUp(
        SetUpOutcome::NeedsPassword { rejected: false },
    ));
    type_in(&mut app, "correct-horse");
    app.on_matrix(MatrixEvent::Security(unverified()));
    type_in(&mut app, "-battery-staple");
    app.on_event(key(KeyCode::Enter));
    let screen = redraw(&mut app, &mut terminal);
    nothing_went_out(&app, &mut commands, &screen);
    let said = words(&screen);
    assert!(said.contains(crate::matrix::SET_UP_ELSEWHERE), "{said}");
    assert!(!screen.contains("Password"), "{screen}");
    // A click where "Set up" was a moment ago presses nothing either.
    let (col, row) = find(&screen, " Close ");
    app.on_event(click(col + 1, row));
    assert!(matches!(app.modal, Some(Modal::Verify(_))));
    wait_guard(&mut app);
    app.on_event(click(col + 1, row));
    assert!(app.modal.is_none(), "{:?}", app.modal);
    nothing_went_out(&app, &mut commands, "");
}

/// Whoever types a recovery key looks for its next group on paper: that is longer than a
/// pause in the typing.
#[test]
fn a_request_waits_behind_a_secret_that_is_half_typed() {
    let recovery_key = |app: &mut App| {
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.open_modal(Modal::Recovery(RecoveryForm::default()));
    };
    let password = |app: &mut App| {
        app.on_matrix(MatrixEvent::Security(Security {
            identity: Identity::Missing,
            ..unverified()
        }));
        app.perform(Action::StartVerification);
        app.on_matrix(MatrixEvent::CrossSigningSetUp(
            SetUpOutcome::NeedsPassword { rejected: false },
        ));
    };
    for open in [&recovery_key as &dyn Fn(&mut App), &password] {
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        open(&mut app);
        type_in(&mut app, "correct horse");
        drain(&mut commands);
        let window = app.modal.as_ref().map(std::mem::discriminant);
        let kind = popup_kind(&app);
        pause(&mut app);
        app.on_matrix(update(1, VerifyStage::Requested));
        app.on_tick();
        assert_eq!(app.modal.as_ref().map(std::mem::discriminant), window);
        assert_eq!(popup_kind(&app), kind);
        assert_ne!(kind, Some(PopupKind::Flow));
        // It is announced meanwhile, also in a small window.
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "◆ answer request");
        // The typing goes on, and nothing of it was lost.
        type_in(&mut app, " battery");
        match &app.modal {
            Some(Modal::Recovery(form)) => {
                assert_eq!(form.key.as_str(), "correct horse battery");
            }
            Some(Modal::Verify(popup)) => assert_eq!(
                popup.password.as_ref().map(LineEdit::as_str),
                Some("correct horse battery")
            ),
            other => panic!("another window: {other:?}"),
        }
        // (The tick has the open room watched for changed identities.)
        assert!(
            drain(&mut commands)
                .iter()
                .all(|c| c.starts_with("Identity"))
        );
        // Closed by the user: now it opens.
        app.on_event(key(KeyCode::Esc));
        assert_ne!(popup_kind(&app), Some(PopupKind::Flow));
        pause(&mut app);
        app.on_tick();
        assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
    }
}

/// Whoever pauses in the middle of a message wants to go on with it: the request waits until
/// the message is sent, and the Enter that sends it answers nothing.
#[test]
fn a_request_waits_until_the_message_is_sent() {
    for asks in [update(1, VerifyStage::Requested), asked_by_a_person()] {
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_in(&mut app, "shall we meet at ");
        pause(&mut app);
        drain(&mut commands);
        app.on_matrix(asks);
        app.on_tick();
        assert!(app.modal.is_none(), "{:?}", app.modal);
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "◆ answer request");
        // However long the pause, and wherever the keys go meanwhile.
        app.perform(Action::Focus(crate::app::Pane::Timeline));
        pause(&mut app);
        app.on_tick();
        app.perform(Action::Focus(crate::app::Pane::Sidebar));
        pause(&mut app);
        app.on_tick();
        assert!(app.modal.is_none(), "{:?}", app.modal);
        app.perform(Action::Focus(crate::app::Pane::Composer));
        type_in(&mut app, "eight?");
        assert_eq!(app.composer.text(), "shall we meet at eight?");
        app.on_event(key(KeyCode::Enter));
        assert!(app.composer.is_empty());
        let sent = drain(&mut commands);
        assert!(sent.iter().any(|c| c.starts_with("Send")), "{sent:?}");
        assert!(!sent.iter().any(|c| c.contains("Verification")), "{sent:?}");
        app.on_tick();
        assert!(app.modal.is_none(), "still typing");
        // Nothing is typed any more: now it opens, and an Enter that comes with it answers
        // nothing.
        pause(&mut app);
        app.on_tick();
        assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
        let sent = drain(&mut commands);
        assert!(!sent.iter().any(|c| c.contains("Verification")), "{sent:?}");
    }
}

/// Every other field that a request could open over.
#[test]
fn a_request_waits_behind_every_field_with_something_in_it() {
    let filter = |app: &mut App| app.perform(Action::FocusRoomFilter);
    let emoji = |app: &mut App| {
        app.perform(Action::Focus(crate::app::Pane::Composer));
        app.perform(Action::OpenEmoji);
    };
    for (open, name) in [
        (&filter as &dyn Fn(&mut App), "room filter"),
        (&emoji, "emoji picker"),
    ] {
        let (mut app, _, _commands) = connected();
        open(&mut app);
        pause(&mut app);
        type_in(&mut app, "ra");
        assert!(app.something_typed(), "{name}");
        pause(&mut app);
        app.on_matrix(update(1, VerifyStage::Requested));
        app.on_tick();
        assert_ne!(popup_kind(&app), Some(PopupKind::Flow), "{name}");
        app.on_event(key(KeyCode::Backspace));
        app.on_event(key(KeyCode::Backspace));
        assert!(!app.something_typed(), "{name}");
        pause(&mut app);
        app.on_tick();
        assert_eq!(popup_kind(&app), Some(PopupKind::Flow), "{name}");
    }
}

/// Nobody has to give up a draft to answer: the status line opens the request at any time,
/// by a click, and "Verify device" by the keys.
#[test]
fn a_waiting_request_opens_over_a_draft_when_the_user_asks_for_it() {
    for by_keys in [false, true] {
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_in(&mut app, "shall we meet at ");
        app.on_matrix(update(1, VerifyStage::Requested));
        assert!(app.modal.is_none());
        // At once, without a pause.
        if by_keys {
            app.on_event(InputEvent::Key(KeyEvent::new(
                KeyCode::Char('p'),
                KeyModifiers::CONTROL,
            )));
            type_in(&mut app, "verify device");
            app.on_event(key(KeyCode::Enter));
        } else {
            let screen = redraw(&mut app, &mut terminal);
            let (col, row) = find(&screen, "answer request");
            app.on_event(click(col + 1, row));
        }
        assert_eq!(popup_kind(&app), Some(PopupKind::Flow), "keys: {by_keys}");
        assert!(!app.verify.deferred);
        drain(&mut commands);
        // Its buttons count after the guard time, as ever.
        let screen = redraw(&mut app, &mut terminal);
        let (col, row) = find(&screen, " Accept ");
        app.on_event(click(col + 1, row));
        assert!(drain(&mut commands).is_empty());
        pause(&mut app);
        app.on_event(click(col + 1, row));
        assert_eq!(drain(&mut commands), ["Verification(Answer(1, Accept))"]);
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.composer.text(), "shall we meet at ");
    }
}

/// A request is over after ten minutes. One that waited so long does not open any more, with
/// or without a word from the worker, which has none while there is no connection.
#[test]
fn a_request_that_ran_out_while_it_waited_does_not_open() {
    for told in [true, false] {
        let (mut app, _, mut commands) = connected();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        type_in(&mut app, "shall we meet at ");
        pause(&mut app);
        app.on_matrix(update(1, VerifyStage::Requested));
        app.on_tick();
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, "◆ answer request");
        drain(&mut commands);
        if told {
            app.on_matrix(update(
                1,
                VerifyStage::Cancelled {
                    reason: "It took too long".into(),
                },
            ));
            let toast = app.toast.as_ref().map(|(said, _)| said.clone());
            assert!(toast.is_some_and(|t| t.contains("It took too long")));
            app.toast = None;
        } else {
            app.verify.came_at = Instant::now().checked_sub(REQUEST_LASTS);
        }
        app.on_tick();
        let screen = redraw(&mut app, &mut terminal);
        assert!(!screen.contains("answer request"), "{screen}");
        app.on_event(key(KeyCode::Enter));
        pause(&mut app);
        app.on_tick();
        assert!(app.modal.is_none(), "{:?}", app.modal);
        let sent = drain(&mut commands);
        assert!(!sent.iter().any(|c| c.contains("Verification")), "{sent:?}");
        // The next one is asked as ever.
        app.on_matrix(update(2, VerifyStage::Requested));
        assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
    }
}

/// An empty field makes way for a request, and then the first keys of the recovery key may
/// come: they press nothing, and nor does the Enter after them.
#[test]
fn keys_for_a_field_that_made_way_answer_no_request() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.open_modal(Modal::Recovery(RecoveryForm::default()));
    pause(&mut app);
    app.on_matrix(update(1, VerifyStage::Requested));
    assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
    drain(&mut commands);
    // Long after the buttons appeared.
    pause(&mut app);
    type_in(&mut app, "EsTx 1234");
    app.on_event(key(KeyCode::Enter));
    app.on_event(InputEvent::Paste("EsTx 1234\n".into()));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
    let screen = redraw(&mut app, &mut terminal);
    nothing_went_out(&app, &mut commands, &screen);
    // A click that comes at once does nothing either, and a moment later it counts.
    let (col, row) = find(&screen, " Accept ");
    app.on_event(click(col + 1, row));
    assert!(drain(&mut commands).is_empty());
    wait_guard(&mut app);
    app.on_event(click(col + 1, row));
    assert_eq!(drain(&mut commands), ["Verification(Answer(1, Accept))"]);
}

/// Whoever looks up again finds the words that say where the field went, not a request in
/// their place: that comes once they are closed.
#[test]
fn a_request_waits_until_the_words_in_place_of_a_field_are_closed() {
    let (mut app, mut terminal, _commands) = connected();
    app.on_matrix(MatrixEvent::Security(without_keys()));
    app.open_modal(Modal::Recovery(RecoveryForm::default()));
    type_in(&mut app, "EsTx 1234");
    app.on_matrix(MatrixEvent::Security(Security {
        signing_keys: true,
        master_key: true,
        recovery: RecoveryStatus::Ready,
        ..without_keys()
    }));
    pause(&mut app);
    app.on_matrix(update(1, VerifyStage::Requested));
    app.on_tick();
    assert_eq!(popup_kind(&app), Some(PopupKind::KeysHere));
    find(&redraw(&mut app, &mut terminal), KEYS_HERE);
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none(), "{:?}", app.modal);
    pause(&mut app);
    app.on_tick();
    assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
}

/// Closing the window it waits behind says nothing about the request: it is not left to the
/// other devices, and opens next.
#[test]
fn closing_another_window_leaves_the_waiting_request_alone() {
    for asks in [update(1, VerifyStage::Requested), asked_by_a_person()] {
        let (mut app, _, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(Security {
            identity: Identity::Missing,
            ..unverified()
        }));
        app.perform(Action::StartVerification);
        app.on_matrix(MatrixEvent::CrossSigningSetUp(
            SetUpOutcome::NeedsPassword { rejected: false },
        ));
        type_in(&mut app, "correct horse");
        app.on_matrix(asks);
        drain(&mut commands);
        app.toast = None;
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert!(app.toast.is_none(), "{:?}", app.toast);
        let sent = drain(&mut commands);
        assert!(!sent.iter().any(|c| c.contains("Verification")), "{sent:?}");
        pause(&mut app);
        app.on_tick();
        assert_eq!(popup_kind(&app), Some(PopupKind::Flow));
    }
}

/// The other device did not sign this one in time, and the user turned to the recovery key.
/// The signature that comes then is told in a note: what is typed stays as it is, and so
/// does its window.
#[test]
fn a_late_signature_leaves_the_recovery_key_that_is_typed() {
    let (mut app, _, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(Security {
        recovery: RecoveryStatus::NeedsKey,
        ..unverified()
    }));
    app.on_matrix(update(1, compare()));
    app.on_matrix(update(1, VerifyStage::Unsigned));
    pause(&mut app);
    app.verify_button(Button::RecoveryKey);
    type_in(&mut app, "EsTx");
    drain(&mut commands);
    app.on_matrix(update(1, VerifyStage::Done));
    app.on_matrix(MatrixEvent::Security(without_keys()));
    type_in(&mut app, " 1234");
    let Some(Modal::Recovery(form)) = &app.modal else {
        panic!("another window: {:?}", app.modal);
    };
    assert_eq!(form.key.as_str(), "EsTx 1234");
    let note = app.toast.as_ref().map(|(text, _)| text.as_str());
    assert_eq!(note, Some("This device is now verified"));
    assert!(drain(&mut commands).is_empty());
}

/// The recovery key helps where the other device's signature does not come. The worker's
/// verification, the status and the answer to the key each have their word, one before the
/// other or not: the device is said to be verified once, and the history to be unlocked once.
#[test]
fn a_recovery_key_that_verifies_this_device_is_told_of_once() {
    let words: [fn() -> MatrixEvent; 3] = [
        || update(1, VerifyStage::Done),
        || {
            MatrixEvent::Security(Security {
                signing_keys: true,
                master_key: true,
                recovery: RecoveryStatus::Ready,
                ..without_keys()
            })
        },
        || MatrixEvent::RecoverResult(Ok(Recovered::All)),
    ];
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let (mut app, _, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(unverified()));
        app.on_matrix(update(1, compare()));
        app.on_matrix(update(1, VerifyStage::Unsigned));
        pause(&mut app);
        app.verify_button(Button::RecoveryKey);
        type_in(&mut app, "EsTx 1234");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(&app.modal, Some(Modal::Recovery(form)) if form.busy));
        drain(&mut commands);
        let mut notes = Vec::new();
        for word in order {
            app.toast = None;
            app.on_matrix(words[word]());
            notes.extend(app.toast.take().map(|(text, _)| text));
        }
        notes.sort();
        assert_eq!(
            notes,
            ["Encrypted history unlocked", "This device is now verified"],
            "{order:?}"
        );
        assert!(app.modal.is_none(), "{order:?}: {:?}", app.modal);
        assert!(app.verify.flow.is_none(), "{order:?}");
    }
}

/// Found on a phone held sideways, where a window has three rows: "Accept" and "Decline"
/// without a word about who asks.
#[test]
fn however_short_the_window_who_asks_and_the_password_show() {
    let short = |app: &mut App, button: &str, whole: &str| {
        let mut shortest = usize::MAX;
        for columns in [36, 41, 60, 80, 110] {
            for rows in 6..40 {
                let mut short = Terminal::new(TestBackend::new(columns, rows)).unwrap();
                let text = redraw(app, &mut short);
                let Some(at) = text.lines().position(|line| line.contains(button)) else {
                    continue;
                };
                let shown = text.lines().position(|line| line.contains(whole));
                assert!(
                    shown.is_some_and(|shown| shown < at),
                    "{columns}x{rows}: {whole:?} not above {button:?} in\n{text}"
                );
                let top = text
                    .lines()
                    .position(|line| line.contains(" Verify this device "));
                shortest = shortest.min(at - top.unwrap_or(0));
            }
        }
        shortest
    };
    let (mut app, _, _commands) = connected();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    app.on_matrix(update(1, VerifyStage::Requested));
    let shortest = short(&mut app, " Accept ", "“Phone (ABCDEFGH)”");
    assert!(shortest <= 3, "no short window was among them: {shortest}");

    let (mut app, _, _commands) = connected();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    app.on_matrix(MatrixEvent::Security(Security {
        identity: Identity::Missing,
        ..unverified()
    }));
    app.perform(Action::StartVerification);
    app.on_matrix(MatrixEvent::CrossSigningSetUp(
        SetUpOutcome::NeedsPassword { rejected: false },
    ));
    // (Its title has the words of the first button.)
    short(&mut app, " Close ", "Password");
}
