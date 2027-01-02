//! Setting up key backup and recovery in the key backup window, a new recovery key, the page
//! that shows it, and the hint after the login (`app/recovery.rs`).

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::{
    RECOVERY_KEY, ROOM, arm, backed, click, connected, devices, done, drain, find, key, new_key,
    on_status, present, recovery, screen, security, sent_recovery, set_up_form, shown_key, toast,
    type_text, with_recovery, without_recovery,
};
use crate::action::Action;
use crate::app::{App, OsRequest};
use crate::devices::{Click, KeysStage};
use crate::input::{InputEvent, KeyCode};
use crate::matrix::{
    BackupStatus, BackupUpload, DeviceTrust, DevicesCmd, DevicesEvent, Identity, MatrixCmd,
    MatrixEvent, RecoveryStatus, ServerBackup, SyncStatus,
};
use crate::modal::{Modal, Setting};
use crate::model::Message;
use crate::platform::Platform;
use crate::ui;
use crate::ui::hit::HitId;

/// A recovery key that was wrapped where it was copied from comes in several lines:
/// all of it is the key, wherever one is asked for. What is not one keeps to its first
/// line.
#[test]
fn a_recovery_key_pasted_over_several_lines_is_put_together() {
    let (one, two) = RECOVERY_KEY.split_at(30);
    let (one, two) = (one.trim(), two.trim());
    let wrapped = [
        format!("{one}\n{two}"),
        format!("  {one}\r\n  {two}\r\n"),
        format!("{one}\r{two}"),
        format!("\n{RECOVERY_KEY}\n"),
        format!(" \r\n\r\n{one}\n\n\t{two}\n \n"),
    ];
    let mut wrong = Vec::new();
    for (at, text) in wrapped.iter().enumerate() {
        let (mut app, _terminal, mut commands) = connected();
        drain(&mut commands);
        app.modal = Some(Modal::Recovery(crate::modal::RecoveryForm::default()));
        app.on_event(InputEvent::Paste(text.clone()));
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        if !matches!(sent.as_slice(), [MatrixCmd::Recover { key }] if key.as_str() == RECOVERY_KEY)
        {
            wrong.push(("the recovery key", at));
        }

        let form = crate::catching::CatchForm::open(Some(crate::matrix::Catching::Off));
        app.modal = Some(Modal::Keys(Box::new(crate::devices::KeysPopup {
            stage: KeysStage::Catch(form),
            focus: None,
        })));
        app.on_event(InputEvent::Paste(text.clone()));
        app.on_event(key(KeyCode::Enter));
        let sent = drain(&mut commands);
        if !matches!(
            sent.as_slice(),
            [MatrixCmd::Devices(DevicesCmd::Catch {
                command: crate::matrix::CatchCmd::On { key, .. },
                ..
            })] if key.as_str() == RECOVERY_KEY
        ) {
            wrong.push(("the key to catch messages with", at));
        }
    }
    assert!(wrong.is_empty(), "not the whole key: {wrong:?}");
}

#[test]
fn recovery_is_set_up_from_the_key_backup_popup_with_the_password_when_asked() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.perform(Action::Setting(Setting::KeyBackup));
    app.on_matrix(backed(&app, ServerBackup::Missing, BackupUpload::Unknown));
    drain(&mut commands);
    let text = screen(&mut app, &mut terminal);
    find(&text, " Set up recovery… ");
    find(&text, "s set up recovery");
    app.on_event(key(KeyCode::Char('s')));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("recovery_set_up_ask", text);
    find(&text, "and gives you a recovery key");
    // Enter on "Set up".
    app.on_event(key(KeyCode::Enter));
    let (request, password) = sent_recovery(&mut commands).expect("set up asked for");
    assert_eq!(password, None);
    find(
        &screen(&mut app, &mut terminal),
        "Setting up key backup and recovery…",
    );
    // Under way: Enter does nothing more, and nothing else can be set up.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent_recovery(&mut commands), None);
    assert_eq!(
        app.palette_context().recovery_set_up_refused,
        Some("under way")
    );
    // The server wants the password.
    app.on_matrix(recovery(
        request,
        crate::matrix::RecoveryOutcome::NeedsPassword { rejected: false },
    ));
    arm(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "asks for your account password");
    type_text(&mut app, "hunter2");
    assert!(!screen(&mut app, &mut terminal).contains("hunter2"));
    app.on_event(key(KeyCode::Enter));
    let (request, password) = sent_recovery(&mut commands).expect("set up again");
    assert_eq!(password.as_deref(), Some("hunter2"));
    // Not that one: asked again, and nothing is left of what was typed.
    app.on_matrix(recovery(
        request,
        crate::matrix::RecoveryOutcome::NeedsPassword { rejected: true },
    ));
    arm(&mut app);
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("recovery_set_up_password", text);
    find(&text, "That password was not accepted.");
    assert_eq!(
        set_up_form(&mut app).unwrap().password().unwrap().as_str(),
        ""
    );
    type_text(&mut app, "right one");
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up once more");
    // Done: the key, in its groups, on a page of its own.
    app.on_matrix(recovery(request, done(false)));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("recovery_key_shown", text);
    find(&text, "EsTx Test Key1 2345 6789");
    find(&text, " I've saved it ");
    assert!(!text.contains("Esc"), "{text}");
    assert!(app.devices.recovery_request.is_none());
}

#[test]
fn the_recovery_key_stays_until_the_user_says_it_is_saved() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
    app.on_matrix(recovery(request, done(false)));
    screen(&mut app, &mut terminal);
    // Neither Esc, nor quitting, nor another popup, nor a click beside it.
    app.on_event(key(KeyCode::Esc));
    assert!(shown_key(&mut app).is_some());
    assert_eq!(toast(&app), crate::app::recovery::SAVE_FIRST);
    app.perform(Action::Quit);
    assert!(!app.should_quit);
    app.on_event(key(KeyCode::F(2)));
    app.perform(Action::Setting(Setting::Sessions));
    assert!(shown_key(&mut app).is_some());
    app.on_event(click(0, 0));
    assert!(shown_key(&mut app).is_some());
    // "I've saved it" right as the key appeared: a key or a tap meant for what was
    // there before does not throw it away.
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, " I've saved it ");
    app.on_event(click(col + 1, row));
    assert!(shown_key(&mut app).is_some());
    // Copy: the key, as it is, to the clipboard.
    app.on_event(key(KeyCode::Char('c')));
    assert_eq!(
        app.pending_copy.take().as_deref().map(String::as_str),
        Some(RECOVERY_KEY)
    );
    find(&screen(&mut app, &mut terminal), "Copied.");
    // Nothing of the key in the app's own description of itself.
    let state = format!("{app:?}");
    for part in ["EsTx", "Key1", "zABC"] {
        assert!(!state.contains(part), "{part} in the app's Debug output");
    }
    arm(&mut app);
    // (The note moved the button.)
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, " I've saved it ");
    app.on_event(click(col + 1, row));
    assert!(on_status(&app));
    assert!(
        toast(&app).starts_with("Recovery is set up."),
        "{}",
        toast(&app)
    );
    // The key is gone with its page.
    assert!(app.devices.pending_key.is_none());
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("EsTx"), "{text}");
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    app.perform(Action::Quit);
    assert!(app.should_quit);
}

#[test]
fn the_recovery_key_is_saved_to_a_file_the_user_names_or_downloaded_in_the_browser() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
    app.on_matrix(recovery(request, done(false)));
    app.on_event(key(KeyCode::Char('s')));
    // The download folder and a name with the date are offered.
    let field = &mut shown_key(&mut app).unwrap().save.as_mut().unwrap().path;
    let path = field.as_str().to_owned();
    assert!(path.contains("matrix-rat-recovery-key-"), "{path}");
    assert!(path.ends_with(".txt"), "{path}");
    // (One that is the same on every machine and every day, for the picture.)
    *field = crate::lineedit::LineEdit::from("~/Downloads/recovery-key.txt");
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("recovery_key_save", text);
    // Esc steps back to the key; the key stays.
    app.on_event(key(KeyCode::Esc));
    assert!(shown_key(&mut app).unwrap().save.is_none());
    app.on_event(key(KeyCode::Char('s')));
    let field = &mut shown_key(&mut app).unwrap().save.as_mut().unwrap().path;
    *field = crate::lineedit::LineEdit::from("/somewhere/safe/my key.txt");
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    let save = sent.iter().find_map(|command| match command {
        MatrixCmd::Devices(DevicesCmd::SaveRecoveryKey {
            request,
            dir,
            name,
            text,
        }) => Some((
            *request,
            dir.clone(),
            name.clone(),
            text.as_str().to_owned(),
        )),
        _ => None,
    });
    let (request, dir, name, file) = save.expect("the key file asked for");
    assert_eq!(dir, std::path::PathBuf::from("/somewhere/safe"));
    assert_eq!(name, "my key.txt");
    assert!(file.contains(RECOVERY_KEY), "{file}");
    assert!(file.contains("@alice:example.org"), "{file}");
    find(&screen(&mut app, &mut terminal), "Saving…");
    // Written (under another name: that one was taken).
    app.on_matrix(devices(DevicesEvent::RecoveryKeySaved {
        request,
        result: Ok("/somewhere/safe/my key (1).txt".into()),
    }));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Saved to /somewhere/safe/my key (1).txt.");
    // What is left to do has the focus, and still waits for the guard time.
    assert_eq!(shown_key(&mut app).unwrap().focused(), Click::KeySaved);
    // A failure says why and keeps the field.
    app.on_event(key(KeyCode::Char('s')));
    app.on_event(key(KeyCode::Enter));
    let request = app.devices.next_request;
    app.on_matrix(devices(DevicesEvent::RecoveryKeySaved {
        request,
        result: Err("Could not save the file: read-only".into()),
    }));
    find(&screen(&mut app, &mut terminal), "read-only");
    assert!(shown_key(&mut app).unwrap().save.is_some());

    // The browser downloads it.
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.set_platform(crate::platform::Platform::Browser);
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
    app.on_matrix(recovery(request, done(false)));
    app.take_os_requests();
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, " Save as .txt… ");
    app.on_event(click(col + 1, row));
    let download = app
        .take_os_requests()
        .into_iter()
        .find_map(|request| match request {
            // As a secret: its text is wiped once the browser has it.
            crate::app::OsRequest::DownloadSecret { name, text } => Some((name, text)),
            _ => None,
        });
    let (name, text) = download.expect("a download");
    assert!(name.starts_with("matrix-rat-recovery-key-"), "{name}");
    assert!(text.contains(RECOVERY_KEY));
    assert!(shown_key(&mut app).unwrap().save.is_none());
    find(&screen(&mut app, &mut terminal), "Downloaded as");
}

/// Whoever saves the recovery key needs its file most where the session ends just then,
/// before the browser had its turn.
#[test]
fn a_recovery_key_being_saved_as_the_session_ends_is_saved() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.set_platform(crate::platform::Platform::Browser);
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
    app.on_matrix(recovery(request, done(false)));
    app.take_os_requests();
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, " Save as .txt… ");
    app.on_event(click(col + 1, row));
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    let saves = app.take_os_requests().into_iter().any(|asked| {
        matches!(asked, crate::app::OsRequest::DownloadSecret { text, .. }
            if text.contains(RECOVERY_KEY))
    });
    assert!(saves);
}

#[test]
fn setting_up_and_a_new_key_are_greyed_with_the_reason() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    // A backup made by another app without recovery: not replaced from here.
    app.perform(Action::Setting(Setting::KeyBackup));
    app.on_matrix(backed(&app, present(12), BackupUpload::Unknown));
    let text = screen(&mut app, &mut terminal);
    find(&text, "does not replace it");
    app.on_event(key(KeyCode::Char('s')));
    assert!(on_status(&app));
    assert!(
        toast(&app).contains("does not replace it"),
        "{}",
        toast(&app)
    );
    assert_eq!(sent_recovery(&mut commands), None);
    let context = app.palette_context();
    assert_eq!(
        context.recovery_set_up_refused,
        Some("a backup from another app is there")
    );
    assert_eq!(
        context.recovery_reset_refused,
        Some("recovery is not set up")
    );
    // Set up, on a device that is not verified: no new key from here.
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Unverified,
        BackupStatus::Inactive,
        RecoveryStatus::Ready,
    )));
    assert_eq!(
        app.palette_context().recovery_reset_refused,
        Some("this device is not verified")
    );
    app.perform(Action::Devices(Click::ResetRecoveryKey));
    assert!(on_status(&app));
    assert!(
        toast(&app).starts_with("This device is not verified"),
        "{}",
        toast(&app)
    );
    // The entries in the command palette say the same.
    let palette = crate::palette::Palette::open(app.palette_context());
    let entry = |click| {
        palette
            .entries
            .iter()
            .find(|entry| entry.target == crate::palette::Target::Action(Action::Devices(click)))
            .expect("the entry")
    };
    let reset = entry(Click::ResetRecoveryKey);
    assert_eq!(reset.title, "Reset recovery key…");
    assert!(!reset.enabled);
    assert_eq!(reset.hint.as_deref(), Some("this device is not verified"));
    let set_up = entry(Click::SetUpRecovery);
    assert!(!set_up.enabled);
    assert_eq!(set_up.hint.as_deref(), Some("set up already"));
    // Not known yet: nothing is offered.
    app.verify.security = None;
    assert_eq!(
        app.palette_context().recovery_set_up_refused,
        Some("status not known yet")
    );
}

/// As a phone shows it: its notice has one row of some 35 letters.
#[test]
fn without_a_connection_that_is_why_nothing_is_known_of_recovery() {
    let mut phone = Terminal::new(TestBackend::new(41, 23)).unwrap();
    for (sync, short, long) in [
        (
            SyncStatus::Synced,
            "status not known yet",
            "Not known yet, try again shortly",
        ),
        (
            SyncStatus::Offline,
            "the server could not be reached",
            "The server could not be reached.",
        ),
    ] {
        let (mut app, _, _commands) = connected();
        app.set_platform(Platform::Browser);
        app.set_key_bar(true);
        app.verify.security = None;
        app.on_matrix(MatrixEvent::Sync(sync));
        let context = app.palette_context();
        assert_eq!(context.recovery_set_up_refused, Some(short));
        assert_eq!(context.recovery_reset_refused, Some(short));
        for click in [Click::SetUpRecovery, Click::ResetRecoveryKey] {
            app.toast = None;
            app.perform(Action::Devices(click));
            find(&screen(&mut app, &mut phone), long);
        }
        // The button that is there as long as nothing is known.
        app.perform(Action::Setting(Setting::KeyBackup));
        app.toast = None;
        app.devices_click(Click::RecoveryKey);
        assert!(toast(&app).starts_with(long), "{}", toast(&app));
    }
}

#[test]
fn a_new_recovery_key_is_made_on_a_verified_device_and_shown_in_the_same_popup() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    let mut terminal_small = Terminal::new(TestBackend::new(80, 24)).unwrap();
    app.perform(Action::Setting(Setting::KeyBackup));
    let text = screen(&mut app, &mut terminal);
    find(&text, " Reset recovery key… ");
    app.on_event(key(KeyCode::Char('r')));
    let text = screen(&mut app, &mut terminal_small);
    insta::assert_snapshot!("recovery_reset_ask", text);
    find(&text, "key stops working, on every device");
    new_key(&mut app);
    let (request, password) = sent_recovery(&mut commands).expect("a new key asked for");
    assert_eq!(password, None);
    find(
        &screen(&mut app, &mut terminal),
        "Making a new recovery key…",
    );
    // The old copies could not all be taken off: said on the key page and after.
    app.on_matrix(recovery(request, done(true)));
    let text = screen(&mut app, &mut terminal_small);
    find(&text, "Your new recovery key");
    find(&text, "the old key may still open them");
    arm(&mut app);
    shown_key(&mut app).unwrap().focus = 2;
    app.on_event(key(KeyCode::Enter));
    assert!(on_status(&app));
    assert!(
        toast(&app).contains("old one may still open"),
        "{}",
        toast(&app)
    );
}

/// The letters of the status page are shortcuts, and one of them asks for a new recovery
/// key: a word that was meant for something else, and its Enter, replace no key, however
/// slowly they are typed.
#[test]
fn a_word_and_an_enter_in_the_key_window_replace_no_recovery_key() {
    let words = ('a'..='z').map(String::from).chain(
        ["remember", "for", "error", "her"]
            .into_iter()
            .map(str::to_owned),
    );
    for word in words {
        for slowly in [false, true] {
            let (mut app, _terminal, mut commands) = with_recovery();
            app.perform(Action::Setting(Setting::KeyBackup));
            assert!(on_status(&app));
            for _ in 0..3 {
                for code in word.chars().map(KeyCode::Char).chain([KeyCode::Enter]) {
                    if slowly {
                        arm(&mut app);
                    }
                    app.on_event(key(code));
                }
            }
            let sent = drain(&mut commands);
            assert!(
                !sent.iter().any(|command| matches!(
                    command,
                    MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey { .. })
                )),
                "{word}, slowly: {slowly}: {sent:?}"
            );
        }
    }
}

/// A key that is there is replaced after two questions only. The second says what is lost,
/// an Enter alone keeps the old key at both, and no answer counts in the first moment.
#[test]
fn a_new_recovery_key_is_asked_for_twice() {
    let (mut app, mut terminal, mut commands) = with_recovery();
    let focused = |app: &mut App| set_up_form(app).and_then(|form| form.focused());
    app.perform(Action::Devices(Click::ResetRecoveryKey));
    assert_eq!(focused(&mut app), Some(Click::Cancel));
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    let text = screen(&mut app, &mut terminal);
    find(&text, "takes the place of the one you have");
    arm(&mut app);
    app.on_event(key(KeyCode::Enter));
    let mut small = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let text = screen(&mut app, &mut small);
    insta::assert_snapshot!("recovery_reset_sure", text);
    find(&text, "The recovery key you have now stops working");
    // At once, on the yes: not yet. Later, without a move: the old key is kept.
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(focused(&mut app), Some(Click::Confirm));
    app.on_event(key(KeyCode::BackTab));
    arm(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert!(on_status(&app));
    assert_eq!(sent_recovery(&mut commands), None);

    // Both answered with yes. Where it did not work, an Enter goes back.
    app.perform(Action::Devices(Click::ResetRecoveryKey));
    new_key(&mut app);
    let (request, _) = sent_recovery(&mut commands).expect("a new key asked for");
    app.on_matrix(recovery(
        request,
        crate::matrix::RecoveryOutcome::Failed("timed out".into()),
    ));
    arm(&mut app);
    assert_eq!(focused(&mut app), Some(Click::Cancel));
    app.on_event(key(KeyCode::BackTab));
    app.on_event(key(KeyCode::Enter));
    assert!(sent_recovery(&mut commands).is_some(), "tried again");

    // The first key needs one yes, at once.
    let (mut app, _terminal, mut commands) = without_recovery();
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    assert!(sent_recovery(&mut commands).is_some());
}

/// Nor does a click on yes count in the first moment, on either of the two pages.
#[test]
fn a_click_on_yes_to_a_new_recovery_key_counts_after_the_first_moment() {
    let (mut app, _terminal, mut commands) = with_recovery();
    app.perform(Action::Devices(Click::ResetRecoveryKey));
    for step in ["Ask", "Sure"] {
        for armed in [false, true] {
            let form = set_up_form(&mut app).expect("the question");
            assert!(form.reset && format!("{form:?}").contains(step), "{form:?}");
            assert_eq!(sent_recovery(&mut commands), None, "{step}");
            if armed {
                arm(&mut app);
            }
            app.perform(Action::Devices(Click::Confirm));
        }
    }
    assert!(sent_recovery(&mut commands).is_some());
}

#[test]
fn a_failed_set_up_says_why_and_can_be_tried_again() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
    app.on_matrix(recovery(
        request,
        crate::matrix::RecoveryOutcome::Failed("Could not set up recovery: timed out".into()),
    ));
    let text = screen(&mut app, &mut terminal);
    find(&text, "timed out");
    find(&text, " Try again ");
    // Right as the answer came: Enter does not count yet.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent_recovery(&mut commands), None);
    arm(&mut app);
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("tried again");
    // A server with an account service: its page, opened on request.
    app.on_matrix(recovery(
        request,
        crate::matrix::RecoveryOutcome::Web {
            url: Some("https://account.example.org/?action=org.matrix.cross_signing_reset".into()),
        },
    ));
    arm(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Approve your new encryption identity");
    app.take_os_requests();
    app.on_event(key(KeyCode::Enter));
    assert!(app.take_os_requests().iter().any(|request| matches!(
        request,
        crate::app::OsRequest::Open(url) if url.starts_with("https://account.example.org/")
    )));
    // A backup turned up meanwhile: nothing was changed, and the way back is all.
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("tried again");
    app.on_matrix(recovery(
        request,
        crate::matrix::RecoveryOutcome::BackupExists,
    ));
    arm(&mut app);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Nothing was changed.");
    app.on_event(key(KeyCode::Enter));
    assert!(on_status(&app));
}

#[test]
fn the_hint_after_login_shows_once_and_not_now_puts_it_away() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.on_tick();
    assert!(app.modal.is_none());
    // The worker found neither recovery nor a backup, and no earlier answer.
    app.on_matrix(devices(DevicesEvent::RecoveryHint));
    // Not over another popup: it waits.
    app.on_event(key(KeyCode::F(2)));
    app.on_tick();
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    app.on_event(key(KeyCode::Esc));
    // Nor while the user is typing.
    app.on_tick();
    assert!(app.modal.is_none());
    app.verify.last_key = None;
    app.on_tick();
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("recovery_hint", text);
    find(&text, "Your account has no key backup.");
    find(&text, " Not now ");
    // An Enter meant for the chat, right as it came, does not set anything up.
    app.on_event(key(KeyCode::Enter));
    assert!(set_up_form(&mut app).is_some());
    assert_eq!(sent_recovery(&mut commands), None);
    // Not now: put away for this login, and not shown again.
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    let sent = drain(&mut commands);
    assert!(
        sent.iter()
            .any(|command| matches!(command, MatrixCmd::Devices(DevicesCmd::DismissRecoveryHint))),
        "{sent:?}"
    );
    app.on_tick();
    assert!(app.modal.is_none());

    // Taken up: it goes too, and leads to the set-up.
    let (mut app, _terminal, mut commands) = without_recovery();
    app.on_matrix(devices(DevicesEvent::RecoveryHint));
    app.on_tick();
    arm(&mut app);
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    assert!(
        sent.iter()
            .any(|command| matches!(command, MatrixCmd::Devices(DevicesCmd::DismissRecoveryHint)))
    );
    assert!(sent.iter().any(|command| matches!(
        command,
        MatrixCmd::Devices(DevicesCmd::SetUpRecovery { password: None, .. })
    )));

    // Recovery set up elsewhere meanwhile: no hint.
    let (mut app, _terminal, _commands) = without_recovery();
    app.on_matrix(devices(DevicesEvent::RecoveryHint));
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Verified,
        BackupStatus::Enabled,
        RecoveryStatus::Ready,
    )));
    app.on_tick();
    assert!(app.modal.is_none());
}

/// Asked to confirm a logout, the settings say what it loses beyond the
/// row's hint: messages not sent yet, and, where key backup is not on, what lets
/// encrypted messages read here open again.
#[test]
fn a_logout_to_confirm_says_what_it_loses() {
    let (mut app, mut terminal, _commands) = with_recovery();
    app.modal = Some(Modal::Settings(crate::modal::SettingsMenu::select_on(
        Setting::Logout,
        false,
        app.platform,
    )));
    let arm = |app: &mut App, armed: bool| {
        app.set_window_asks(armed.then_some(crate::app::question::About::Logout));
    };
    // Backed up, nothing waiting: the hint as ever.
    arm(&mut app, true);
    app.on_matrix(MatrixEvent::Queued {
        request: None,
        queued: crate::matrix::Queued::Nothing,
        drafts: Vec::new(),
    });
    assert_eq!(app.logout_losses(), None);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Ends this session"), "{text}");

    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Verified,
        BackupStatus::Inactive,
        RecoveryStatus::NotSetUp,
    )));
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Key backup is not on"), "{text}");
    // Not before Log out is chosen once.
    arm(&mut app, false);
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("Key backup is not on"), "{text}");
    arm(&mut app, true);

    let room = app.rooms.iter_mut().find(|room| room.id == ROOM).unwrap();
    room.messages.push(Message {
        state: crate::model::SendState::Failed,
        ..Message::default()
    });
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("Some messages are not sent yet, and key backup is"),
        "{text}"
    );
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Verified,
        BackupStatus::Enabled,
        RecoveryStatus::Ready,
    )));
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("Some messages are not sent yet: logging out drops"),
        "{text}"
    );
    // Stores set aside at earlier logins of the account go with a logout: said too.
    app.on_matrix(MatrixEvent::EarlierStores(2));
    assert!(
        app.logout_losses()
            .is_some_and(|text| text.contains("also deletes the 2 stores kept here")),
        "{:?}",
        app.logout_losses()
    );
    app.rooms
        .iter_mut()
        .for_each(|room| room.messages.retain(|message| !message.failed_any()));
    app.on_matrix(MatrixEvent::EarlierStores(1));
    let text = screen(&mut app, &mut terminal);
    assert!(
        text.contains("Logging out also deletes the store kept"),
        "{text}"
    );
    // A session's end forgets the count.
    app.reset_session();
    assert_eq!(app.earlier_stores, 0);
}

fn key_confirmed(sent: &[MatrixCmd]) -> bool {
    sent.iter()
        .any(|command| matches!(command, MatrixCmd::Devices(DevicesCmd::KeyConfirmed)))
}

/// The app ended before "I've saved it": at the next start the worker says
/// so, and the app offers a new key, "I have it" or later. Only "I have it" and a
/// new key said to be saved stop the next start from asking.
#[test]
fn a_key_never_said_to_be_saved_is_offered_anew() {
    let (mut app, mut terminal, mut commands) = with_recovery();
    app.on_matrix(devices(DevicesEvent::KeyUnconfirmed));
    app.verify.last_key = None;
    app.on_tick();
    let text = screen(&mut app, &mut terminal);
    find(
        &text,
        "matrix-rat closed before you said your recovery key was saved",
    );
    find(&text, " Make a new key ");
    find(&text, " I have it ");
    find(&text, " Later ");
    // An Enter right as it came does nothing.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent_recovery(&mut commands), None);
    // Later: closed, nothing remembered, and not again in this session.
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert!(!key_confirmed(&drain(&mut commands)));
    app.on_tick();
    assert!(app.modal.is_none());
    // Until then the status page does not say that the key unlocks anything.
    let unsaved = "! Recovery is set up, but you have not said";
    let ready = "✓ Recovery is set up: your recovery key";
    app.perform(Action::Setting(Setting::KeyBackup));
    let text = screen(&mut app, &mut terminal);
    find(&text, unsaved);
    find(&text, "Reset recovery key…");
    assert!(!text.contains(ready), "{text}");

    // I have it: no start asks again.
    let (mut app, mut terminal, mut commands) = with_recovery();
    app.on_matrix(devices(DevicesEvent::KeyUnconfirmed));
    app.verify.last_key = None;
    app.on_tick();
    arm(&mut app);
    app.on_event(key(KeyCode::BackTab));
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert!(key_confirmed(&drain(&mut commands)));
    app.perform(Action::Setting(Setting::KeyBackup));
    find(&screen(&mut app, &mut terminal), ready);

    // A new key: made, shown, and once said to be saved, no start asks again.
    let (mut app, mut terminal, mut commands) = with_recovery();
    app.on_matrix(devices(DevicesEvent::KeyUnconfirmed));
    app.verify.last_key = None;
    app.on_tick();
    // An Enter alone is "Later" here.
    assert_eq!(
        set_up_form(&mut app).and_then(|form| form.focused()),
        Some(Click::Cancel)
    );
    new_key(&mut app);
    let sent = drain(&mut commands);
    let request = sent
        .iter()
        .find_map(|command| match command {
            MatrixCmd::Devices(DevicesCmd::ResetRecoveryKey { request, .. }) => Some(*request),
            _ => None,
        })
        .expect("a new key asked for");
    assert!(!key_confirmed(&sent));
    app.on_matrix(recovery(
        request,
        crate::matrix::RecoveryOutcome::Done {
            key: crate::matrix::RecoveryKey::new(
                "EsTx Abcd Efgh Ijkl Mnop Qrst Uvwx Yzab Cdef Ghij Klmn Opqr".to_owned(),
            ),
            old_key_left: false,
        },
    ));
    assert!(shown_key(&mut app).is_some());
    arm(&mut app);
    app.devices_click(Click::KeySaved);
    assert!(shown_key(&mut app).is_none());
    assert!(key_confirmed(&drain(&mut commands)));
    app.modal = None;
    app.perform(Action::Setting(Setting::KeyBackup));
    find(&screen(&mut app, &mut terminal), ready);

    // Where no new key can be made here (an unverified device), it is not offered.
    let (mut app, _terminal, _commands) = without_recovery();
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Unverified,
        BackupStatus::Enabled,
        RecoveryStatus::Ready,
    )));
    app.on_matrix(devices(DevicesEvent::KeyUnconfirmed));
    app.verify.last_key = None;
    app.on_tick();
    assert!(app.modal.is_none());
}

#[test]
fn a_recovery_key_on_screen_is_shown_again_after_the_login_is_renewed() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
    app.on_matrix(recovery(request, done(false)));
    // The server ended the login (the device stays): the form takes the key's place.
    app.on_matrix(MatrixEvent::NeedReauth {
        target: crate::matrix::ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:example.org".into(),
            device_id: "DEV1".into(),
            kind: crate::matrix::ReauthKind::Password,
            client_id: None,
        },
        reason: "Your session expired.".into(),
    });
    assert!(matches!(app.modal, Some(Modal::Login(_))));
    app.on_tick();
    assert!(matches!(app.modal, Some(Modal::Login(_))));
    // Logged in again: the key comes back, still waiting for "I've saved it".
    app.modal = None;
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_tick();
    assert!(shown_key(&mut app).is_some());
    find(&screen(&mut app, &mut terminal), "EsTx Test Key1");
    // A login that ends for good takes it along.
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(app.devices.pending_key.is_none());
    assert!(shown_key(&mut app).is_none());
}

#[test]
fn a_recovery_key_that_comes_behind_another_popup_is_shown_when_it_closes() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
    // Esc while it is under way: back, and the request goes on.
    app.on_event(key(KeyCode::Esc));
    assert!(on_status(&app));
    find(
        &screen(&mut app, &mut terminal),
        "Under way: the recovery key is shown",
    );
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::F(2)));
    app.on_matrix(recovery(request, done(false)));
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    assert!(
        toast(&app).starts_with("Your recovery key is ready"),
        "{}",
        toast(&app)
    );
    assert!(format!("{:?}", app.devices).contains("pending_key: true"));
    app.on_tick();
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    app.on_event(key(KeyCode::Esc));
    app.on_tick();
    assert!(shown_key(&mut app).is_some());
    assert!(app.devices.pending_key.is_none());
    find(&screen(&mut app, &mut terminal), "EsTx Test Key1");
}

/// The key on screen, from a set-up just done.
fn key_on_screen() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
    let (mut app, terminal, mut commands) = without_recovery();
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
    app.on_matrix(recovery(request, done(false)));
    assert!(shown_key(&mut app).is_some());
    (app, terminal, commands)
}

#[test]
fn a_copy_of_the_key_that_failed_no_longer_says_copied() {
    let (mut app, mut terminal, _commands) = key_on_screen();
    app.on_event(key(KeyCode::Char('c')));
    assert!(app.take_pending_copy().is_some());
    find(&screen(&mut app, &mut terminal), "Copied.");
    // The browser could not put it on the clipboard after all.
    app.on_copy_failed();
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("Copied."), "{text}");
    find(&text, "could not be copied");
    find(&text, "Save it as a .txt file");
    assert_eq!(toast(&app), "Could not copy");
    assert!(shown_key(&mut app).is_some());
}

#[test]
fn a_copy_of_the_key_not_sent_yet_goes_with_the_session() {
    let (mut app, _terminal, _commands) = key_on_screen();
    app.on_event(key(KeyCode::Char('c')));
    assert!(app.pending_copy.is_some());
    // (Wiped as it is dropped: `Zeroizing`.)
    app.reset_session();
    assert!(app.take_pending_copy().is_none());
}

/// A tap on the browser's Reload pill (an update is offered): what the app asked.
fn click_reload(app: &mut App, terminal: &mut Terminal<TestBackend>) -> Vec<OsRequest> {
    // (A toast takes the place of the offer on the status line.)
    app.toast = None;
    screen(app, terminal);
    let pill = app
        .hits
        .rect_of(HitId::UpdateReload)
        .expect("the Reload pill");
    app.take_os_requests();
    app.clicks_apart();
    app.on_event(click(pill.x, pill.y));
    app.take_os_requests()
}

#[test]
fn quitting_while_recovery_is_set_up_asks_once_more() {
    let (mut app, _terminal, mut commands) = without_recovery();
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    sent_recovery(&mut commands).expect("set up asked for");
    // The first Quit waits, and says what a second one does.
    app.perform(Action::Quit);
    assert!(!app.should_quit);
    assert_eq!(
        toast(&app),
        "Recovery is being set up. Quit again to leave anyway: its key would not be \
         shown."
    );
    assert!(app.recovery_at_stake());
    // A second one too late is a first one again.
    app.quitting.was_long_ago();
    app.toast = None;
    app.perform(Action::Quit);
    assert!(!app.should_quit);
    assert!(toast(&app).contains("Quit again"), "{}", toast(&app));
    // Soon after: the app ends.
    app.perform(Action::Quit);
    assert!(app.should_quit);
}

#[test]
fn reloading_while_a_new_key_is_made_asks_once_more() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.set_platform(crate::platform::Platform::Browser);
    app.set_update_banner(crate::app::UpdateBanner::Offer);
    app.perform(Action::Setting(Setting::KeyBackup));
    app.on_event(key(KeyCode::Char('r')));
    new_key(&mut app);
    sent_recovery(&mut commands).expect("a new key asked for");
    let asked = click_reload(&mut app, &mut terminal);
    assert!(!asked.contains(&OsRequest::ApplyUpdate), "{asked:?}");
    assert_eq!(
        toast(&app),
        "A new recovery key is being made. Reload again to leave anyway: it would not be \
         shown."
    );
    assert!(app.recovery_at_stake());
    assert_eq!(
        app.reload_loses(),
        crate::app::ReloadLoses {
            recovery_key: true,
            ..Default::default()
        }
    );
    // The second one of a double click is no answer.
    app.toast = None;
    screen(&mut app, &mut terminal);
    let pill = app.hits.rect_of(HitId::UpdateReload).unwrap();
    app.click_right_after();
    app.on_event(click(pill.x, pill.y));
    let asked = app.take_os_requests();
    assert!(!asked.contains(&OsRequest::ApplyUpdate), "{asked:?}");
    // The second: the page loads again, and the browser does not ask a third time.
    assert_eq!(
        click_reload(&mut app, &mut terminal),
        vec![OsRequest::ApplyUpdate]
    );
    assert!(!app.recovery_at_stake() && !app.reload_held());
}

#[test]
fn once_the_answer_came_quitting_and_reloading_go_ahead_at_once() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
    app.perform(Action::Quit);
    assert!(!app.should_quit);
    app.on_matrix(recovery(
        request,
        crate::matrix::RecoveryOutcome::Failed("Could not set up recovery".into()),
    ));
    assert!(!app.recovery_at_stake());
    app.perform(Action::Quit);
    assert!(app.should_quit);
    app.set_platform(crate::platform::Platform::Browser);
    app.set_update_banner(crate::app::UpdateBanner::Offer);
    assert_eq!(
        click_reload(&mut app, &mut terminal),
        vec![OsRequest::ApplyUpdate]
    );
}

#[test]
fn the_browser_reloads_only_once_the_recovery_key_is_saved() {
    let (mut app, mut terminal, _commands) = key_on_screen();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_update_banner(crate::app::UpdateBanner::Offer);
    let asked = click_reload(&mut app, &mut terminal);
    assert!(!asked.contains(&OsRequest::ApplyUpdate), "{asked:?}");
    assert_eq!(toast(&app), crate::app::recovery::SAVE_FIRST);
    assert!(shown_key(&mut app).is_some());
    // Nor while it waits behind another popup to be shown.
    let shown = app.take_shown_recovery_key();
    app.devices.pending_key = shown;
    app.modal = None;
    app.perform(Action::Setting(Setting::Sessions));
    let asked = click_reload(&mut app, &mut terminal);
    assert!(!asked.contains(&OsRequest::ApplyUpdate), "{asked:?}");
    assert_eq!(toast(&app), crate::app::recovery::SAVE_FIRST);
    // Saved: the page loads again.
    app.devices.pending_key = None;
    app.modal = None;
    assert_eq!(
        click_reload(&mut app, &mut terminal),
        vec![OsRequest::ApplyUpdate]
    );
}

#[test]
fn a_recovery_answer_to_another_request_changes_nothing() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
    for outcome in [
        done(false),
        crate::matrix::RecoveryOutcome::NeedsPassword { rejected: false },
        crate::matrix::RecoveryOutcome::Failed("Could not set up recovery".into()),
    ] {
        app.on_matrix(recovery(request + 1, outcome));
        assert!(shown_key(&mut app).is_none());
        assert!(app.devices.pending_key.is_none());
        assert_eq!(set_up_form(&mut app).unwrap().request, Some(request));
        assert_eq!(app.devices.recovery_request, Some(request));
        assert_eq!(toast(&app), "");
    }
    find(
        &screen(&mut app, &mut terminal),
        "Setting up key backup and recovery…",
    );
    app.on_matrix(recovery(request, done(false)));
    assert!(shown_key(&mut app).is_some());
}

#[test]
fn a_recovery_key_that_comes_with_nothing_open_is_shown_at_once() {
    let (mut app, mut terminal, mut commands) = without_recovery();
    app.perform(Action::Devices(Click::SetUpRecovery));
    app.on_event(key(KeyCode::Enter));
    let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
    // Back, and the popup closed, while it is under way.
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    app.on_matrix(recovery(request, done(false)));
    assert!(shown_key(&mut app).is_some());
    assert!(app.devices.pending_key.is_none());
    assert!(!toast(&app).starts_with("Your recovery key is ready"));
    find(&screen(&mut app, &mut terminal), "EsTx Test Key1");
}

/// The key page has shortcuts of its own (`c`, `s`): it does not open over a message that is
/// being written. Whoever wants to leave meanwhile is shown it at once.
#[test]
fn a_recovery_key_that_comes_over_a_draft_waits_until_it_is_sent() {
    for leaves in [false, true] {
        let (mut app, mut terminal, mut commands) = without_recovery();
        app.perform(Action::Devices(Click::SetUpRecovery));
        app.on_event(key(KeyCode::Enter));
        let (request, _) = sent_recovery(&mut commands).expect("set up asked for");
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        app.perform(Action::Focus(crate::app::Pane::Composer));
        for c in "see you".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.after_a_pause();
        app.on_matrix(recovery(request, done(false)));
        app.on_tick();
        assert!(app.modal.is_none(), "{:?}", app.modal);
        find(
            &screen(&mut app, &mut terminal),
            "shown once your text is sent or cleared",
        );
        if leaves {
            app.perform(Action::Quit);
            assert!(!app.should_quit);
            assert_eq!(toast(&app), crate::app::recovery::SAVE_FIRST);
        } else {
            app.on_event(key(KeyCode::Enter));
            assert!(app.composer.is_empty());
            app.on_tick();
        }
        assert!(shown_key(&mut app).is_some(), "leaves: {leaves}");
        assert!(app.devices.pending_key.is_none());
        find(&screen(&mut app, &mut terminal), "EsTx Test Key1");
    }
}

/// On a phone (41×23 with the touch key bar, 36×24 with it and without), every
/// button of the steps of recovery shows whole, and a tap on it reaches it: the
/// words give way where the screen is short.
#[test]
fn every_recovery_button_shows_whole_on_a_phone() {
    use crate::devices::KeysPopup;
    use crate::recovery::{SetUpForm, SetUpStep, ShownKey};

    #[derive(Clone, Copy, Debug)]
    enum Stage {
        /// The hint after login, on an account without an identity yet.
        Hint,
        /// Approval on the account's web page.
        Web,
        /// A new key: the question, and the one that asks again.
        Reset,
        Sure,
        /// The status page, with "Reset recovery key…", its widest button.
        Status,
        Key,
    }
    for (width, height, key_bar) in [(41, 23, true), (36, 24, false), (36, 24, true)] {
        for stage in [
            Stage::Hint,
            Stage::Web,
            Stage::Reset,
            Stage::Sure,
            Stage::Status,
            Stage::Key,
        ] {
            let (mut app, _, _commands) = without_recovery();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(key_bar);
            let mut security = app.verify.security.unwrap();
            let (keys_stage, buttons): (KeysStage, Vec<(&str, Click)>) = match stage {
                Stage::Hint => {
                    security.identity = Identity::Missing;
                    let form = SetUpForm::new(false, true);
                    let buttons = form.buttons();
                    (KeysStage::SetUp(form), buttons)
                }
                Stage::Web => {
                    let mut form = SetUpForm::new(false, false);
                    form.step = SetUpStep::Web {
                        url: Some(
                            "https://account.example.org/account/?action=org.matrix.\
                             cross_signing_reset"
                                .into(),
                        ),
                    };
                    let buttons = form.buttons();
                    (KeysStage::SetUp(form), buttons)
                }
                Stage::Reset | Stage::Sure => {
                    let mut form = SetUpForm::new(true, false);
                    if matches!(stage, Stage::Sure) {
                        form.show(SetUpStep::Sure);
                    }
                    let buttons = form.buttons();
                    (KeysStage::SetUp(form), buttons)
                }
                Stage::Status => {
                    security.recovery = RecoveryStatus::Ready;
                    let labels = [
                        " Reset recovery key… ",
                        " Catch messages… ",
                        " Export keys… ",
                        " Import keys… ",
                        " Close ",
                    ];
                    let clicks = crate::devices::status_buttons(Some(security));
                    assert_eq!(clicks[0], Click::ResetRecoveryKey);
                    (KeysStage::Status, labels.into_iter().zip(clicks).collect())
                }
                Stage::Key => {
                    let key = crate::matrix::RecoveryKey::new(RECOVERY_KEY.to_owned());
                    (
                        KeysStage::Key(ShownKey::new(key, false, false)),
                        vec![
                            (" Copy ", Click::CopyKey),
                            (" Save as .txt… ", Click::SaveKey),
                            (" I've saved it ", Click::KeySaved),
                        ],
                    )
                }
            };
            app.verify.security = Some(security);
            app.modal = Some(Modal::Keys(Box::new(KeysPopup {
                stage: keys_stage,
                focus: None,
            })));
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
            let buffer = terminal.backend().buffer().clone();
            let at = format!("{stage:?} at {width}x{height}, key bar {key_bar}");
            for (label, click) in buttons {
                let id = HitId::Do(Action::Devices(click));
                let rect = app
                    .hits
                    .rect_of(id)
                    .unwrap_or_else(|| panic!("no {label:?}: {at}"));
                assert_eq!(rect.height, 1, "{label:?}: {at}");
                assert_eq!(
                    rect.width as usize,
                    crate::text::width(label),
                    "{label:?} cut: {at}"
                );
                let drawn: String = (rect.x..rect.right())
                    .map(|x| buffer[(x, rect.y)].symbol())
                    .collect();
                assert_eq!(drawn, label, "{at}");
                assert_eq!(app.hits.at(rect.x, rect.y), Some(id), "{label:?}: {at}");
            }
        }
    }
}

/// While the key's file gets its name, in a window of any size: the key stands there
/// whole with what has the focus, before what became of the file and before the tip. A
/// window with too few rows says that the key is cut. What became of the file has the place of the
/// title where it has no other.
#[test]
fn the_recovery_key_has_the_first_claim_on_a_low_window() {
    use crate::recovery::{SaveForm, ShownKey};

    let screen = |(width, height): (u16, u16), focus: Option<usize>, error: Option<&str>| {
        let mut app = App::demo();
        let key = crate::matrix::RecoveryKey::new(RECOVERY_KEY.to_owned());
        let mut shown = ShownKey::new(key, false, false);
        shown.save = focus.map(|focus| SaveForm {
            path: crate::lineedit::LineEdit::from("key.txt"),
            focus,
            request: None,
            error: error.map(str::to_owned),
        });
        app.modal = Some(Modal::Keys(Box::new(crate::devices::KeysPopup {
            stage: KeysStage::Key(shown),
            focus: None,
        })));
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        let inside = app.hits.rect_of(HitId::Overlay).unwrap();
        let buffer = terminal.backend().buffer();
        let cells = (inside.y + 1..inside.bottom() - 1)
            .flat_map(|y| (inside.x + 1..inside.right() - 1).map(move |x| (x, y)));
        let text: String = cells.map(|at| buffer[at].symbol()).collect();
        let words: Vec<&str> = text.split_whitespace().collect();
        let title = (inside.x..inside.right()).map(|x| buffer[(x, inside.y)].symbol());
        (words.join(" "), title.collect::<String>(), app)
    };
    let shows = |app: &App, click| {
        let id = HitId::Do(Action::Devices(click));
        app.hits.rect_of(id).is_some()
    };
    for width in 22..=100 {
        let inside = usize::from(width.min(72)) - 6;
        let parts = crate::recovery::key_rows(RECOVERY_KEY, inside - 2).len();
        for height in 6..=20 {
            for focus in [
                None,
                Some(0),
                Some(SaveForm::CONFIRM),
                Some(SaveForm::CANCEL),
            ] {
                for error in [None, Some("No such folder.")] {
                    let (text, title, app) = screen((width, height), focus, error);
                    let at = format!("{width}x{height}, {focus:?}, {error:?}: {text}");
                    match focus {
                        None => assert!(shows(&app, Click::KeySaved), "{at}"),
                        Some(0) => assert!(app.text_focus_rect().is_some(), "{at}"),
                        Some(SaveForm::CONFIRM) => assert!(shows(&app, Click::Confirm), "{at}"),
                        Some(_) => assert!(shows(&app, Click::Cancel), "{at}"),
                    }
                    // Below the margin, inside the frame. "Copy" has the focus and "I've
                    // saved it" is the way out: beside each other where that is wide enough.
                    let rows = usize::from(height) - 3;
                    let two = focus.is_none() && inside < 23;
                    if rows >= parts + 1 + usize::from(two) {
                        assert!(text.contains(RECOVERY_KEY), "{at}");
                    }
                    if !text.contains(RECOVERY_KEY) {
                        let start = text.find(&RECOVERY_KEY[..4]).expect(&at);
                        let (part, _) = text[start..].split_once('…').expect(&at);
                        assert!(RECOVERY_KEY.starts_with(part), "{at}");
                    }
                    if error.is_some() && focus.is_some() {
                        let below = text.contains("No such folder.");
                        assert!(below || rows < parts + 2, "{at}");
                        let place = if below {
                            "Your recovery key"
                        } else {
                            "No such folder."
                        };
                        let place: String = place.chars().take(15).collect();
                        assert!(title.contains(&place), "{title}: {at}");
                    }
                }
            }
        }
    }
    // With the file's name and both buttons.
    for size in [(100, 6), (41, 7)] {
        let (text, _, app) = screen(size, Some(0), None);
        assert!(text.contains(RECOVERY_KEY), "{size:?}: {text}");
        assert!(shows(&app, Click::Confirm) && shows(&app, Click::Cancel));
        assert!(app.text_focus_rect().is_some());
        assert!(!text.contains("Only you"), "{size:?}: {text}");
    }
    // The tip comes with the first row that nothing else needs.
    assert!(screen((41, 8), Some(0), None).0.contains("Only you"));
}

/// What the last button did with the key, and what is wrong with the old one, is told in the place
/// of the title where the key and its buttons leave no row for it.
#[test]
fn what_became_of_the_recovery_key_is_told_in_the_lowest_window_too() {
    let screen = |(width, height): (u16, u16), copied: bool, old_key_left: bool| {
        let (mut app, ..) = connected();
        let recovery_key = crate::matrix::RecoveryKey::new(RECOVERY_KEY.to_owned());
        let shown = crate::recovery::ShownKey::new(recovery_key, true, old_key_left);
        app.modal = Some(Modal::Keys(Box::new(crate::devices::KeysPopup {
            stage: KeysStage::Key(shown),
            focus: None,
        })));
        if copied {
            app.on_event(key(KeyCode::Char('c')));
            app.on_copy_failed();
            // (It says less, and goes again.)
            app.toast = None;
        }
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        let shown = terminal.backend().to_string();
        assert!(shown.contains("EsTx Test"), "{width}x{height}: {shown}");
        shown
    };
    for (size, sentence) in [((41, 7), false), ((60, 6), false), ((41, 24), true)] {
        for (copied, left, words) in [
            (true, false, "The key could not be"),
            (true, true, "The key could not be"),
            (false, true, "The copies of your keys"),
        ] {
            let shown = screen(size, copied, left);
            assert!(shown.contains(words), "{size:?}: {shown}");
            assert_eq!(shown.contains("Your new recovery key"), sentence, "{shown}");
        }
        // And nothing else is.
        assert!(screen(size, false, false).contains("Your new recovery key"));
    }
}
