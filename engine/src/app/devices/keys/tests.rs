use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::action::Action;
use crate::app::App;
use crate::app::devices::tests::{
    backed, click, connected, drain, find, key, on_status, present, screen, security, set_up_form,
    toast, type_text,
};
use crate::input::KeyCode;
use crate::matrix::{
    BackupStatus, BackupUpload, DeviceTrust, DevicesCmd, MatrixCmd, MatrixEvent, RecoveryStatus,
    ServerBackup,
};
use crate::modal::{Modal, Setting};

#[test]
fn key_backup_status_and_the_recovery_key() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(key(KeyCode::F(2)));
    drain(&mut commands);
    // The row is below the edge of a window this low: up from the first row
    // wraps to the last ones and the menu scrolls to them.
    app.on_event(key(KeyCode::Up));
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "Key backup");
    app.on_event(click(col, row));
    assert!(matches!(app.modal, Some(Modal::Keys(_))));
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [MatrixCmd::Devices(DevicesCmd::Watch(Some(_)))]
    ));
    app.on_matrix(backed(&app, present(1234), BackupUpload::Idle));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("keys_popup_ok", text);
    find(
        &text,
        "The server has a key backup (version 7): 1234 message keys.",
    );
    find(&text, "No keys are waiting to be uploaded.");
    // Nothing to unlock: the key is not asked for.
    app.on_event(key(KeyCode::Char('k')));
    assert!(on_status(&app));
    assert!(
        toast(&app).starts_with("Nothing to unlock"),
        "{}",
        toast(&app)
    );

    // A device that still needs the key: say so, and take it.
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Unverified,
        BackupStatus::Inactive,
        RecoveryStatus::NeedsKey,
    )));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("keys_popup_needs_key", text);
    find(
        &text,
        "This device cannot read the backup: enter your recovery",
    );
    let (col, row) = find(&text, " Enter recovery key ");
    app.on_event(click(col + 1, row));
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    type_text(&mut app, "EsTj 1234");
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    assert!(
        matches!(sent.as_slice(), [MatrixCmd::Recover { key }] if key.as_str() == "EsTj 1234"),
        "{sent:?}"
    );
    app.on_tick();
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [MatrixCmd::Devices(DevicesCmd::Watch(None))]
    ));

    // No backup and no recovery: what to do is said, nothing is offered.
    app.on_matrix(MatrixEvent::RecoverResult(Err("no".into())));
    app.on_event(key(KeyCode::Esc));
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Verified,
        BackupStatus::Inactive,
        RecoveryStatus::NotSetUp,
    )));
    app.perform(Action::Setting(Setting::KeyBackup));
    app.on_matrix(backed(&app, ServerBackup::Missing, BackupUpload::Unknown));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("keys_popup_nothing", text);
    find(&text, "There is no key backup on the server");
    // Enter is "Close" until the focus is moved.
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    app.perform(Action::Setting(Setting::KeyBackup));
    // The first button sets recovery up instead.
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    assert!(set_up_form(&mut app).is_some());
    app.on_event(key(KeyCode::Esc));
    assert!(on_status(&app));
    app.on_event(key(KeyCode::Char('k')));
    assert!(toast(&app).contains("no recovery key"), "{}", toast(&app));
}

#[test]
fn the_backup_is_only_called_backed_up_as_far_as_that_was_seen() {
    let (mut app, mut terminal, _commands) = connected();
    app.perform(Action::Setting(Setting::KeyBackup));
    // The server has not answered (yet, or at all): nothing good about its side.
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("keys_popup_unchecked", text);
    find(&text, "Could not ask the server");
    find(&text, "whether the");
    assert!(!text.contains("The server has"), "{text}");
    // It has one, and uploads are still running, then fail, then are through.
    app.on_matrix(backed(
        &app,
        present(10),
        BackupUpload::Uploading { done: 3, total: 40 },
    ));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Uploading keys: 3 of 40 are in the backup so far.");
    assert!(!text.contains("No keys are waiting"), "{text}");
    app.on_matrix(backed(&app, present(10), BackupUpload::Failed));
    find(
        &screen(&mut app, &mut terminal),
        "The last upload of keys failed.",
    );
    app.on_matrix(backed(&app, present(40), BackupUpload::Idle));
    find(
        &screen(&mut app, &mut terminal),
        "No keys are waiting to be uploaded.",
    );
    // Gone from the server while this device still counts on it.
    app.on_matrix(backed(&app, ServerBackup::Missing, BackupUpload::Idle));
    find(
        &screen(&mut app, &mut terminal),
        "This device still expects a backup",
    );
    // The settings row: red for what needs doing, not for what is in progress.
    app.on_event(key(KeyCode::Esc));
    let row_style = |app: &mut App, terminal: &mut Terminal<TestBackend>, value: &str| {
        app.on_event(key(KeyCode::F(2)));
        // From the first row up to the last: the menu scrolls down to it.
        app.on_event(key(KeyCode::Up));
        let text = screen(app, terminal);
        let (col, row) = find(&text, value);
        let style = terminal.backend().buffer()[(col, row)].style();
        app.on_event(key(KeyCode::Esc));
        style
    };
    let error = app.theme.style(crate::theme::Role::Error);
    for (backup, recovery, value, red) in [
        (
            BackupStatus::Enabling,
            RecoveryStatus::Ready,
            "turning on…",
            false,
        ),
        (
            BackupStatus::Downloading,
            RecoveryStatus::Ready,
            "downloading keys…",
            false,
        ),
        (
            BackupStatus::Inactive,
            RecoveryStatus::Ready,
            "not in use on this device",
            false,
        ),
        (BackupStatus::Enabled, RecoveryStatus::Ready, "on  ", false),
        (
            BackupStatus::Inactive,
            RecoveryStatus::NeedsKey,
            "this device needs the recovery key",
            true,
        ),
    ] {
        app.on_matrix(MatrixEvent::Security(security(
            DeviceTrust::Verified,
            backup,
            recovery,
        )));
        // The recovery prompt that opens by itself is not what is looked at here.
        if matches!(app.modal, Some(Modal::Recovery(_))) {
            app.on_event(key(KeyCode::Esc));
        }
        let style = row_style(&mut app, &mut terminal, value);
        assert_eq!(style.fg == error.fg, red, "{value}");
    }
}
