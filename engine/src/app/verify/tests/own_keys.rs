//! The keys of this device and those that sign for the account: whether they are there, and what the user
//! is told if they are not.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::{
    click, compare, connected, drain, find, key, popup_kind, redraw, stop_typing, unverified,
    update, wait_guard, without_keys, words,
};
use crate::action::Action;
use crate::app::App;
use crate::input::KeyCode;
use crate::matrix::{
    DeviceTrust, Identity, MatrixCmd, MatrixEvent, OwnKeys, RecoveryStatus, Security, VerifyStage,
    VerifyUpdate,
};
use crate::modal::Modal;
use crate::time::Instant;
use crate::verify::{KEYS_GRACE, KEYS_LOST, KEYS_SENT_AGAIN, PeopleRefusal, PopupKind, Standing};

#[test]
fn missing_keys_offer_verifying_again_or_the_recovery_key() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(without_keys()));
    assert_eq!(
        app.setting_value(crate::modal::Setting::Encryption),
        "verified, but without the signing keys, Enter to fix"
    );
    // The status line says so, and a click on it opens the ways out.
    let screen = redraw(&mut app, &mut terminal);
    let (col, row) = find(&screen, "keys missing");
    app.on_event(click(col + 2, row));
    assert_eq!(popup_kind(&app), Some(PopupKind::KeysMissing));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "did not get your signing keys");
    find(&screen, "lacks the signing keys");
    find(&screen, "Enter recovery key");
    assert!(drain(&mut commands).is_empty());
    // Enter alone closes: saying yes takes a choice.
    wait_guard(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert!(drain(&mut commands).is_empty());

    // Verify again: a new verification of this device.
    app.perform(Action::StartVerification);
    let screen = redraw(&mut app, &mut terminal);
    let (col, row) = find(&screen, "Verify again");
    app.on_event(click(col + 2, row));
    assert!(drain(&mut commands).is_empty(), "inside the guard time");
    wait_guard(&mut app);
    app.on_event(click(col + 2, row));
    assert_eq!(drain(&mut commands), ["Verification(Request)"]);
    assert!(app.modal.is_none());

    // Enter recovery key: the recovery form.
    app.perform(Action::StartVerification);
    wait_guard(&mut app);
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    assert!(drain(&mut commands).is_empty());

    // The keys come while the popup is open: it shows the status instead.
    app.modal = None;
    app.perform(Action::StartVerification);
    assert_eq!(popup_kind(&app), Some(PopupKind::KeysMissing));
    app.on_matrix(MatrixEvent::Security(Security {
        signing_keys: true,
        master_key: true,
        ..without_keys()
    }));
    assert_eq!(popup_kind(&app), Some(PopupKind::Status));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "this device can verify others");
    assert!(!screen.contains("keys missing"), "{screen}");
}

/// From an unverified device to the Done screen of its verification, with the
/// keys about to come.
fn verified_just_now() -> (
    App,
    Terminal<TestBackend>,
    tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>,
) {
    let (mut app, mut terminal, mut commands) = connected();
    stop_typing(&mut app);
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.perform(Action::StartVerification);
    assert_eq!(drain(&mut commands), ["Verification(Request)"]);
    app.on_matrix(update(1, VerifyStage::Waiting));
    app.on_matrix(update(1, compare()));
    app.on_matrix(update(1, VerifyStage::Done));
    app.on_matrix(MatrixEvent::Security(without_keys()));
    assert!(app.verify.done_at.is_some());
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Your other device sends it the keys");
    assert!(!screen.contains("keys missing"), "{screen}");
    assert!(!screen.contains("Verify again"), "{screen}");
    (app, terminal, commands)
}

/// Lets the grace time for the keys pass.
fn grace_over(app: &mut App) {
    app.verify.done_at = Instant::now().checked_sub(KEYS_GRACE);
}

#[test]
fn keys_that_do_not_come_are_mentioned_after_the_grace_time() {
    let (mut app, mut terminal, mut commands) = verified_just_now();
    // Within the grace time: nothing to redraw.
    app.dirty = false;
    app.verify_tick();
    assert!(!app.dirty);
    // Over: redrawn once, with no key pressed and nothing from the server.
    grace_over(&mut app);
    app.verify_tick();
    assert!(app.dirty);
    app.dirty = false;
    app.verify_tick();
    assert!(!app.dirty);
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "The signing keys did not come");
    find(&screen, "keys missing");
    // The buttons are new: a moment before they count. (The button, not the line
    // above it, which says "Verify again, or …".)
    let (col, row) = find(&screen, "Verify again ");
    app.on_event(click(col + 2, row));
    assert!(drain(&mut commands).is_empty());
    wait_guard(&mut app);
    app.on_event(click(col + 2, row));
    assert_eq!(drain(&mut commands), ["Verification(Request)"]);
    assert!(app.modal.is_none());
    assert!(app.verify.flow.is_none());
    // The new verification starts over: no grace, no warning until it ends.
    app.on_matrix(update(2, VerifyStage::Waiting));
    assert!(app.verify.done_at.is_none());
    assert!(!app.verify.keys_warned);
    let screen = redraw(&mut app, &mut terminal);
    assert!(!screen.contains("keys missing"), "{screen}");
    app.on_matrix(update(2, VerifyStage::Done));
    assert!(app.verify.done_at.is_some());
    // Logging out forgets it.
    app.reset_session();
    assert!(app.verify.done_at.is_none());
    assert!(!app.verify.keys_warned);
}

#[test]
fn keys_that_came_in_time_are_not_mentioned() {
    let (mut app, mut terminal, _commands) = verified_just_now();
    app.on_matrix(MatrixEvent::Security(Security {
        signing_keys: true,
        master_key: true,
        ..without_keys()
    }));
    grace_over(&mut app);
    app.dirty = false;
    app.verify_tick();
    assert!(!app.dirty);
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Your other device sends it the keys");
    assert!(!screen.contains("did not come"), "{screen}");
    assert!(!screen.contains("keys missing"), "{screen}");
}

#[test]
fn the_order_of_the_answers_is_asked_for_only_while_it_matters() {
    let (mut app, mut terminal, _commands) = connected();
    let order = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
        let screen = redraw(app, terminal);
        if screen.contains("here first") {
            "this one first"
        } else if screen.contains("first, then here") {
            "the other one first"
        } else {
            "none"
        }
    };
    let compare_with = |this_device, peer_verified| {
        MatrixEvent::Verification(VerifyUpdate {
            flow: 1,
            peer: "Phone (ABCDEFGH)".into(),
            own: true,
            one_device: false,
            this_device,
            peer_verified,
            stage: compare(),
        })
    };
    // This device is new: the other one confirms first.
    app.on_matrix(MatrixEvent::Security(unverified()));
    app.on_matrix(compare_with(true, true));
    assert_eq!(order(&mut app, &mut terminal), "the other one first");
    // It is verified already, only without the keys: the other one trusts it, and
    // answers whatever the order.
    app.on_matrix(MatrixEvent::Security(without_keys()));
    assert_eq!(order(&mut app, &mut terminal), "none");
    // This device vouches for a new one: this one confirms first.
    app.on_matrix(MatrixEvent::Security(Security {
        signing_keys: true,
        master_key: true,
        ..without_keys()
    }));
    app.on_matrix(compare_with(false, false));
    assert_eq!(order(&mut app, &mut terminal), "this one first");
    // ...unless this device trusts it already.
    app.on_matrix(compare_with(false, true));
    assert_eq!(order(&mut app, &mut terminal), "none");
    // Someone else: no such advice.
    app.on_matrix(MatrixEvent::Verification(VerifyUpdate {
        flow: 1,
        peer: "@friend:example.org".into(),
        own: false,
        one_device: false,
        this_device: false,
        peer_verified: false,
        stage: compare(),
    }));
    assert_eq!(order(&mut app, &mut terminal), "none");
}

/// A device that is as it should be, but for its keys on the server.
fn with_own_keys(own_keys: OwnKeys) -> MatrixEvent {
    MatrixEvent::Security(Security {
        signing_keys: true,
        master_key: true,
        recovery: RecoveryStatus::Ready,
        own_keys,
        ..without_keys()
    })
}

/// The server had lost this device's keys and has them again: the user reads what that
/// means, all of it on the smallest screen, and once.
#[test]
fn keys_that_were_sent_again_are_told_once_in_a_window_that_stays() {
    for (found, text) in [
        (OwnKeys::SentAgain, KEYS_SENT_AGAIN),
        (OwnKeys::Lost, KEYS_LOST),
    ] {
        let (mut app, _, mut commands) = connected();
        let mut small = Terminal::new(TestBackend::new(41, 12)).unwrap();
        app.on_matrix(with_own_keys(OwnKeys::There));
        app.on_matrix(with_own_keys(OwnKeys::Gone));
        assert!(app.modal.is_none() && app.toast.is_none(), "not yet");
        app.on_matrix(with_own_keys(found));
        let screen = redraw(&mut app, &mut small);
        assert!(words(&screen).contains(text), "{screen}");
        let Some(Modal::Toast(note)) = &mut app.modal else {
            panic!("no window:\n{screen}");
        };
        assert!(
            note.is_unasked(),
            "it does not go by a key meant for the chat"
        );
        note.settle();
        app.after_a_pause();
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none(), "read");
        // Something else changed.
        app.on_matrix(match with_own_keys(found) {
            MatrixEvent::Security(security) => MatrixEvent::Security(Security {
                devices: 7,
                ..security
            }),
            other => other,
        });
        app.tell_later_tick();
        assert!(app.modal.is_none(), "once");
        assert!(drain(&mut commands).is_empty(), "nothing by itself");
    }
}

/// It waits for what is typed, like everything that has to be read.
#[test]
fn keys_that_were_sent_again_are_told_after_what_is_typed() {
    let (mut app, _, _commands) = connected();
    app.verify.last_key = Some(Instant::now());
    app.on_matrix(with_own_keys(OwnKeys::SentAgain));
    assert!(app.modal.is_none(), "not over what is typed");
    stop_typing(&mut app);
    app.tell_later_tick();
    assert!(matches!(&app.modal, Some(Modal::Toast(note)) if note.text == KEYS_SENT_AGAIN));
}

/// Every state of a device without its own keys on the server, as far as the rest goes.
fn without_own_keys() -> Vec<Security> {
    let mut all = Vec::new();
    for own_keys in [OwnKeys::Gone, OwnKeys::Lost] {
        for device in [
            DeviceTrust::Verified,
            DeviceTrust::Unverified,
            DeviceTrust::Unknown,
        ] {
            for identity in [Identity::Present, Identity::Missing, Identity::Unknown] {
                for bits in 0..8 {
                    all.push(Security {
                        device,
                        identity,
                        replaced: bits & 1 != 0,
                        signing_keys: bits & 2 != 0,
                        master_key: bits & 2 != 0,
                        other_devices: bits & 4 != 0,
                        recovery: RecoveryStatus::Ready,
                        own_keys,
                        ..without_keys()
                    });
                }
            }
        }
    }
    all
}

/// Nobody can encrypt for this device, whatever else is known of it: every place that says
/// how it stands says that, and nothing is begun that takes a device which is fine. (A new
/// place of the kind is to ask [`Security::standing`], and belongs in here. See
/// `who_looks_at_the_trust_alone_has_a_reason`.)
#[test]
fn nothing_takes_a_device_without_its_own_keys_for_one_that_is_fine() {
    use crate::devices::{Tone, trust_here, trust_tone};
    use crate::matrix::{Session, SessionTrust};
    use crate::verify::{Hint, describe, missing_keys_note, setting};
    const GONE: &str = "others cannot encrypt for it";
    for security in without_own_keys() {
        let what = format!("{security:?}");
        assert_eq!(security.standing(), Standing::OwnKeysGone, "{what}");
        let (text, tone) = setting(Some(security));
        assert_eq!(text, "others cannot encrypt for it, Enter for details");
        assert_eq!(tone, Tone::Warn);
        let rows = describe(&security);
        assert_eq!(rows[0], ("This device", GONE), "{what}");
        assert!(!rows[1].1.contains("this device can"), "{what}: {rows:?}");
        let this = Session {
            device_id: "DEVICE".into(),
            name: None,
            last_seen: None,
            last_ip: None,
            current: true,
            trust: SessionTrust::Verified,
        };
        for vouched in [true, false] {
            let stands = trust_here(&this, security.own_keys);
            assert_eq!(trust_tone(stands, vouched), Tone::Warn, "{what}");
        }

        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(Security {
            device: DeviceTrust::Unverified,
            ..security
        }));
        app.modal = None;
        app.toast = None;
        app.on_matrix(MatrixEvent::Security(security));
        assert!(app.toast.is_none(), "{what}: {:?}", app.toast);
        let now = Instant::now();
        assert_eq!(app.verify.hint(false, now), Some(Hint::OwnKeysGone));
        let refused = app.verify.people_refusal(now);
        assert_eq!(refused, Some(PeopleRefusal::OwnKeysGone), "{what}");
        let refused = app.grant_refusal();
        assert_eq!(refused, Some(crate::grant::Refusal::OwnKeysGone), "{what}");
        // Also while there is no connection.
        for live in [true, false] {
            app.session_restarting = !live;
            app.modal = None;
            app.perform(Action::StartVerification);
            assert_eq!(popup_kind(&app), Some(PopupKind::Status), "{what}");
        }
        let screen = redraw(&mut app, &mut terminal);
        find(&screen, &format!("This device    {GONE}"));
        let note = missing_keys_note(&security).unwrap();
        assert!(words(&screen).contains(note), "{screen}");
        assert!(drain(&mut commands).is_empty(), "{what}");

        app.modal = None;
        app.perform(Action::Doctor);
        let screen = redraw(&mut app, &mut terminal);
        assert!(words(&screen).contains(GONE), "{screen}");
        let Some(Modal::Doctor(doctor)) = &app.modal else {
            panic!("{what}: no report");
        };
        let first = &doctor.report.sections[0];
        assert_eq!(first.title, "Encryption");
        let [line] = first.lines.as_slice() else {
            panic!("{what}: {first:?}");
        };
        assert_eq!((line.label, line.value.as_str()), rows[0]);
        assert_eq!(line.hint.as_deref(), Some(note));
        assert_eq!(line.level, crate::doctor::Level::Missing);
    }
}

/// The status line says it once nothing is open any more, with a way to more about it, and
/// before all else that it could say of this device.
#[test]
fn the_status_line_says_that_the_devices_keys_are_gone() {
    for own_keys in [OwnKeys::Gone, OwnKeys::Lost] {
        for device in [DeviceTrust::Verified, DeviceTrust::Unverified] {
            let (mut app, mut terminal, _commands) = connected();
            app.on_matrix(MatrixEvent::Security(Security {
                own_keys,
                device,
                ..without_keys()
            }));
            app.modal = None;
            let screen = redraw(&mut app, &mut terminal);
            find(&screen, "⚠ device keys gone");
            assert!(!screen.contains("unverified device"), "{screen}");
        }
    }
}

/// The window with the status turns to what became of the keys by itself: the same is not
/// told once more after it. In any other case it is.
#[test]
fn what_the_open_status_says_is_not_told_again() {
    for open in [true, false] {
        let (mut app, mut terminal, _commands) = connected();
        app.on_matrix(with_own_keys(OwnKeys::Gone));
        if open {
            app.perform(Action::StartVerification);
            assert_eq!(popup_kind(&app), Some(PopupKind::Status));
        }
        app.on_matrix(with_own_keys(OwnKeys::Lost));
        let screen = redraw(&mut app, &mut terminal);
        assert!(words(&screen).contains(KEYS_LOST), "{screen}");
        assert_eq!(popup_kind(&app), open.then_some(PopupKind::Status));
        assert!(app.tell_later.is_empty() && app.toast.is_none());
    }
    // That they are there again, it does not say.
    let (mut app, _, _commands) = connected();
    app.on_matrix(with_own_keys(OwnKeys::Gone));
    app.perform(Action::StartVerification);
    app.on_matrix(with_own_keys(OwnKeys::SentAgain));
    assert_eq!(app.tell_later, [KEYS_SENT_AGAIN]);
}

/// Whether this device is verified is one part of how it stands. Whoever looks at that part
/// alone is counted here, with the reason: all others ask [`Security::standing`].
#[test]
fn who_looks_at_the_trust_alone_has_a_reason() {
    let reasons = [
        // Whether the other device's signature came, which has its own window; and the
        // notice of that, which asks for the standing, too.
        ("app/verify.rs", 2),
        // All three signing keys go to a new device: beside the standing.
        ("app/grant.rs", 1),
        // Whether it can vouch for another session: after the standing was asked.
        ("app/devices/sessions.rs", 1),
        // What it takes to read the backup: no matter who can encrypt for this device.
        ("devices.rs", 1),
        // Nor for the recovery, which is even needed more then.
        ("recovery.rs", 2),
        // The stored device that catches messages has keys of its own.
        ("catching.rs", 1),
        // What helps to read a message that came without its key.
        ("model/undecrypted.rs", 2),
        // The standing itself, two parts of it, and the rows with the single facts.
        ("verify.rs", 5),
        // Which of the two confirms first.
        ("ui/verify.rs", 1),
    ];
    // (The worker, in `matrix`, is who finds it out.)
    let found: Vec<_> = crate::sources::of_the_program()
        .into_iter()
        .filter(|(name, _)| !name.starts_with("matrix/"))
        .map(|(name, code)| (name, code.matches("DeviceTrust::Verified").count()))
        .filter(|(_, times)| *times > 0)
        .collect();
    let mut reasons = reasons.map(|(name, times)| (name.to_owned(), times));
    reasons.sort();
    assert_eq!(found, reasons);
}

/// The keys are there: nothing is wrong with the device.
#[test]
fn a_device_whose_keys_are_there_is_called_verified() {
    for own_keys in [OwnKeys::There, OwnKeys::SentAgain] {
        let (mut app, _, _commands) = connected();
        app.on_matrix(with_own_keys(own_keys));
        assert_eq!(
            crate::verify::setting_text(app.verify.security),
            "this device is verified"
        );
    }
}
