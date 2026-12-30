use crate::action::Action;
use crate::app::App;
use crate::app::devices::tests::{
    EVENT, ROOM, click, connected, drain, find, key, locked, retried, screen, security, toast,
    type_text,
};
use crate::input::KeyCode;
use crate::matrix::{BackupStatus, DeviceTrust, MatrixCmd, MatrixEvent, RecoveryStatus, Retried};
use crate::modal::Modal;
use crate::model::UtdWhy;

#[test]
fn an_undecryptable_message_says_why_and_can_be_tried_again() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Unverified,
        BackupStatus::Inactive,
        RecoveryStatus::NeedsKey,
    )));
    app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
    drain(&mut commands);
    let text = screen(&mut app, &mut terminal);
    find(
        &text,
        "Unable to decrypt: sent before this device was logged in.",
    );
    // The newest message is the one that could not be decrypted.
    app.perform(Action::SelectOlder);
    app.perform(Action::ContextMenu);
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("undecryptable_menu", text);
    let (col, row) = find(&text, "Try decrypting again");
    app.on_event(click(col, row));
    let sent = drain(&mut commands);
    assert!(
        matches!(
            sent.as_slice(),
            [MatrixCmd::RetryDecryption { room_id, event_id }]
                if room_id == ROOM && event_id == EVENT
        ),
        "{sent:?}"
    );
    assert_eq!(toast(&app), "Looking for the key again…");
    // An answer about some other message is not this one's: no reason is named,
    // and this one stays waited for.
    app.on_matrix(retried("$other:example.org", Ok(Retried::StillLocked)));
    assert_eq!(toast(&app), "Still no key for that message");
    // Still nothing: what would help is said.
    app.on_matrix(retried(EVENT, Ok(Retried::StillLocked)));
    assert!(
        toast(&app).contains("Verify this device"),
        "{}",
        toast(&app)
    );
    assert!(app.devices.retried.is_empty());
    // By key; this time it works.
    app.on_event(key(KeyCode::Char('d')));
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [MatrixCmd::RetryDecryption { .. }]
    ));
    app.on_matrix(retried(EVENT, Ok(Retried::Decrypted)));
    assert_eq!(toast(&app), "Decrypted");
    app.on_matrix(retried(
        EVENT,
        Err("this message is no longer loaded".into()),
    ));
    assert_eq!(
        toast(&app),
        "Could not try again: this message is no longer loaded"
    );
    // Gone from the timeline is not called a success.
    app.on_matrix(retried(EVENT, Ok(Retried::Gone)));
    assert!(toast(&app).starts_with("That message is no longer shown here"));
    // What is remembered of retries stays small.
    for n in 0..100 {
        app.devices.retried.insert(format!("$e{n}"), UtdWhy::NoKey);
        app.on_event(key(KeyCode::Char('d')));
    }
    assert!(app.devices.retried.len() <= crate::devices::DevicesState::RETRIES + 1);
    drain(&mut commands);

    // A readable message has nothing to try, in the menu or by key.
    app.perform(Action::SelectOlder);
    app.perform(Action::ContextMenu);
    assert!(!screen(&mut app, &mut terminal).contains("Try decrypting again"));
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Char('d')));
    assert!(drain(&mut commands).is_empty());
    assert_eq!(toast(&app), "This message is not waiting for a key");
}

/// A device that made the account's encryption identity itself is verified by that, and no
/// other device can open the key backup for it: only the recovery key does.
#[test]
fn an_old_message_asks_a_verified_device_for_the_recovery_key_and_leads_there() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    let status = |device, recovery| {
        MatrixEvent::Security(security(device, BackupStatus::Inactive, recovery))
    };
    let old = "Unable to decrypt: sent before this device was logged in.";
    let shown = |app: &App| app.messages()[1].body.clone();
    app.on_matrix(status(DeviceTrust::Unverified, RecoveryStatus::NeedsKey));
    app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
    assert_eq!(shown(&app), format!("{old} Verify this device to read it"));
    app.on_matrix(status(DeviceTrust::Verified, RecoveryStatus::NeedsKey));
    let recovery_key = format!("{old} Enter your recovery key to read it");
    assert_eq!(shown(&app), recovery_key);
    find(&screen(&mut app, &mut terminal), "recovery key");
    // The worker sends the messages again, with the reason the SDK found once.
    app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
    assert_eq!(shown(&app), recovery_key);
    app.perform(Action::SelectOlder);
    app.perform(Action::MessageDetails);
    let details = screen(&mut app, &mut terminal);
    assert!(!details.contains("Verify this"), "{details}");
    app.on_event(key(KeyCode::Esc));
    // Trying again says the same.
    app.on_event(key(KeyCode::Char('d')));
    drain(&mut commands);
    app.on_matrix(retried(EVENT, Ok(Retried::StillLocked)));
    assert!(
        toast(&app).contains("Enter your recovery key"),
        "{}",
        toast(&app)
    );
    // And its menu leads there.
    app.perform(Action::ContextMenu);
    let (col, row) = find(&screen(&mut app, &mut terminal), "Enter recovery key…");
    app.on_event(click(col, row));
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    app.on_event(key(KeyCode::Esc));
    // After a restart the SDK knows no reason any more.
    app.on_matrix(locked(&app, UtdWhy::NoKey));
    assert!(
        shown(&app).ends_with("Your recovery key may bring it"),
        "{}",
        shown(&app)
    );
    // With the backup open there is nothing left to enter.
    app.on_matrix(status(DeviceTrust::Verified, RecoveryStatus::Ready));
    assert_eq!(shown(&app), UtdWhy::NoKey.text());
    app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
    assert_eq!(shown(&app), UtdWhy::NoKey.text());
    app.perform(Action::ContextMenu);
    let menu = screen(&mut app, &mut terminal);
    find(&menu, "Try decrypting again");
    assert!(!menu.contains("Enter recovery key"), "{menu}");
    app.on_event(key(KeyCode::Esc));
    // Another identity took the place of the one made here: verifying helps again.
    app.on_matrix(status(DeviceTrust::Unverified, RecoveryStatus::NeedsKey));
    assert_eq!(shown(&app), format!("{old} Verify this device to read it"));
}

/// The labels in the menu of the message that could not be decrypted, which is the newest.
/// The menu is closed again.
fn menu_of_the_locked_one(app: &mut App) -> Vec<String> {
    app.timeline.selected = None;
    app.perform(Action::SelectOlder);
    app.perform(Action::ContextMenu);
    let Some(Modal::Menu(menu)) = &app.modal else {
        panic!("no menu: {:?}", app.modal);
    };
    let labels = menu.items.iter().map(|item| item.label.clone()).collect();
    app.on_event(key(KeyCode::Esc));
    labels
}

const TRY_AGAIN: &str = "Try decrypting again";

const ENTER_KEY: &str = "Enter recovery key…";

/// The recovery key verifies a device as another device does, and opens the backup: the
/// message goes on asking for the one, and its menu leads to the other.
#[test]
fn a_device_that_is_not_verified_gets_to_the_recovery_key_from_an_unreadable_message() {
    for why in [
        UtdWhy::HistoryNeedsVerification,
        UtdWhy::NoKey,
        UtdWhy::WithheldUnverified,
    ] {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Unverified,
            BackupStatus::Inactive,
            RecoveryStatus::NeedsKey,
        )));
        app.on_matrix(locked(&app, why));
        assert_eq!(app.messages()[1].body, why.text());
        let labels = menu_of_the_locked_one(&mut app);
        let at = labels.iter().position(|label| label == TRY_AGAIN);
        assert_eq!(
            at.and_then(|at| labels.get(at + 1)).map(String::as_str),
            Some(ENTER_KEY),
            "{why:?}: {labels:?}"
        );
        app.perform(Action::ContextMenu);
        let (col, row) = find(&screen(&mut app, &mut terminal), ENTER_KEY);
        drain(&mut commands);
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::Recovery(_))), "{why:?}");
    }
}

#[test]
fn the_recovery_key_is_not_offered_at_a_message_it_cannot_help_with() {
    let (mut app, _terminal, _commands) = connected();
    let status = |recovery| {
        let device = DeviceTrust::Unverified;
        MatrixEvent::Security(security(device, BackupStatus::Inactive, recovery))
    };
    // Without a recovery key there is none to enter, and none is asked for where that is
    // not known yet, or where everything is open already.
    for recovery in [
        RecoveryStatus::NotSetUp,
        RecoveryStatus::Unknown,
        RecoveryStatus::Ready,
    ] {
        app.on_matrix(status(recovery));
        app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
        let labels = menu_of_the_locked_one(&mut app);
        assert!(labels.iter().any(|label| label == TRY_AGAIN), "{labels:?}");
        assert!(
            !labels.iter().any(|label| label == ENTER_KEY),
            "{recovery:?}: {labels:?}"
        );
    }
    app.on_matrix(status(RecoveryStatus::NeedsKey));
    for why in [
        UtdWhy::SentBeforeJoin,
        UtdWhy::HistoryNoBackup,
        UtdWhy::Withheld,
        UtdWhy::SenderIdentityChanged,
        UtdWhy::SenderDeviceUnsigned,
        UtdWhy::SenderDeviceUnknown,
        UtdWhy::Unsupported,
        UtdWhy::Malformed,
    ] {
        app.on_matrix(locked(&app, why));
        let labels = menu_of_the_locked_one(&mut app);
        assert!(labels.iter().any(|label| label == TRY_AGAIN), "{labels:?}");
        assert!(
            !labels.iter().any(|label| label == ENTER_KEY),
            "{why:?}: {labels:?}"
        );
    }
}

/// Its window can be closed while a key is at work: another one is not asked for until the
/// worker has said how it went, or can say it no more.
#[test]
fn the_recovery_key_is_not_offered_while_one_is_at_work() {
    let ends: [fn() -> MatrixEvent; 2] = [
        || MatrixEvent::RecoverResult(Err("bad key".into())),
        || MatrixEvent::SessionRestarting,
    ];
    for end in ends {
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Unverified,
            BackupStatus::Inactive,
            RecoveryStatus::NeedsKey,
        )));
        app.on_matrix(locked(&app, UtdWhy::HistoryNeedsVerification));
        let offered = |app: &mut App| {
            let labels = menu_of_the_locked_one(app);
            labels.iter().any(|label| label == ENTER_KEY)
        };
        assert!(offered(&mut app));
        app.open_modal(Modal::Recovery(crate::modal::RecoveryForm::default()));
        type_text(&mut app, "EsTx 1234");
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        drain(&mut commands);
        assert!(!offered(&mut app));
        app.on_matrix(end());
        assert!(offered(&mut app));
    }
}
