use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::tests::{
    alt, arm_recovery, click, commands_sent, connected, drain, drawn, find, key, key_mod, redraw,
    screen_text, summary, type_text,
};
use crate::config::Config;
use crate::input::{InputEvent, KeyCode, KeyModifiers};
use crate::matrix::{
    MatrixCmd, MatrixEvent, MatrixHandle, Recovered, RecoveryStatus, RoomCategory,
};
use crate::modal::{LoginForm, Modal, RecoveryForm};
use crate::time::Instant;
use crate::ui;

#[test]
fn login_flow() {
    let (handle, _commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
    app.rooms.clear();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    redraw(&mut app, &mut terminal);
    // Homeserver is prefilled; replace it, then fill in the rest.
    for _ in 0.."matrix.org".len() {
        app.on_event(key(KeyCode::Backspace));
    }
    type_text(&mut app, "example.org");
    app.on_event(key(KeyCode::Enter));
    type_text(&mut app, "alice");
    app.on_event(key(KeyCode::Tab));
    type_text(&mut app, "secret");
    app.on_event(key(KeyCode::Enter));
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("login form closed early");
    };
    assert_eq!(
        (form.homeserver.as_str(), form.username.as_str()),
        ("example.org", "alice")
    );
    assert!(form.busy.is_some());
    // The password is not kept around after submitting.
    assert!(form.password.is_empty());
    // Input is locked while busy.
    type_text(&mut app, "x");
    redraw(&mut app, &mut terminal);

    app.on_matrix(MatrixEvent::LoginFailed("wrong password".into()));
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("login form closed on failure");
    };
    assert!(form.busy.is_none());
    assert_eq!(form.error.as_deref(), Some("wrong password"));
    redraw(&mut app, &mut terminal);
    find(&terminal, "wrong password");

    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    assert!(app.modal.is_none());
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    // The login was typed a moment ago: asked at the pause.
    assert!(app.modal.is_none());
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    arm_recovery(&mut app);
    type_text(&mut app, "EsTc 1234");
    app.on_event(key(KeyCode::Enter));
    app.on_matrix(MatrixEvent::RecoverResult(Err("bad key".into())));
    redraw(&mut app, &mut terminal);
    find(&terminal, "bad key");
    app.on_matrix(MatrixEvent::RecoverResult(Ok(Recovered::All)));
    assert!(app.modal.is_none());
    // Asked once per session only.
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    pause_typing(&mut app);
    assert!(app.modal.is_none());

    // A new login starts clean and asks again, once the emoji picker and the help
    // are closed (it waits for them, as for the typing); Ctrl-Z still works behind a
    // popup.
    type_text(&mut app, "left over");
    app.on_matrix(MatrixEvent::NeedLogin {
        reason: Some("expired".into()),
    });
    assert!(app.composer.is_empty() && app.rooms.is_empty() && app.user_id.is_none());
    app.on_event(key_mod(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert!(app.suspend_requested);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_event(alt('e'));
    app.help_open = true;
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Emoji(_))));
    assert!(app.help_open);
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("Unlock encrypted history"));
    // The emoji picker closes; the help is still open.
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert!(app.help_open);
    pause_typing(&mut app);
    assert!(app.modal.is_none());
    redraw(&mut app, &mut terminal);
    assert!(!screen_text(&terminal).contains("Unlock encrypted history"));
    // The help closes too: now it is asked.
    app.on_event(key(KeyCode::Esc));
    assert!(!app.help_open);
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    redraw(&mut app, &mut terminal);
    find(&terminal, "Unlock encrypted history");
    type_text(&mut app, "abc");
    app.on_event(key_mod(KeyCode::Char('u'), KeyModifiers::CONTROL));
    let Some(Modal::Recovery(form)) = &app.modal else {
        unreachable!()
    };
    assert!(form.key.is_empty());
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "Later");
    app.on_event(click(col, row));
    assert!(app.modal.is_none());
}

/// A recovery the user asked for (the window opened from the keys or the
/// verification popup, before any prompt) counts as the session's prompt: a
/// "needs the key" coming after it succeeded does not open the window again.
#[test]
fn a_recovery_that_succeeded_is_not_asked_for_again() {
    let (mut app, _terminal) = drawn();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.open_modal(Modal::Recovery(RecoveryForm::default()));
    type_text(&mut app, "EsTc 1234");
    app.on_event(key(KeyCode::Enter));
    app.on_matrix(MatrixEvent::RecoverResult(Ok(Recovered::All)));
    assert!(app.modal.is_none());
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    assert!(app.modal.is_none());
    pause_typing(&mut app);
    assert!(app.modal.is_none());
}

/// The user paused typing (rather than waiting for it), and the tick saw it.
fn pause_typing(app: &mut App) {
    app.after_a_pause();
    app.on_tick();
}

/// The recovery key popup does not open in the middle of typing (what is typed
/// would go into its key field, and an Enter would send it as a key): it waits for
/// the pause, and so does a room given on the command line.
#[test]
fn the_recovery_key_is_asked_for_at_a_pause_in_the_typing() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    drain(&mut commands);
    assert_eq!(app.focus, Pane::Composer);
    type_text(&mut app, "Lounge");
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    assert!(app.modal.is_none());
    // A room given on the command line waits too: the key comes first.
    app.startup_target = Some("!b:example.org".into());
    type_text(&mut app, " plans");
    app.on_tick();
    assert!(app.modal.is_none());
    assert_eq!(app.composer.text(), "Lounge plans");
    assert!(app.startup_target.is_some());
    // The Enter sends the message, not a key.
    app.on_event(key(KeyCode::Enter));
    assert!(app.composer.is_empty());
    let sent = drain(&mut commands);
    assert!(!sent.iter().any(|command| command == "Recover"), "{sent:?}");
    app.on_tick();
    assert!(app.modal.is_none());

    // The pause: asked now, with an empty key field.
    pause_typing(&mut app);
    let Some(Modal::Recovery(form)) = &app.modal else {
        panic!("not asked at the pause: {:?}", app.modal);
    };
    assert!(form.key.is_empty());
    redraw(&mut app, &mut terminal);
    find(&terminal, "Unlock");
    assert!(app.startup_target.is_some());
    // Later: the room given opens, and the popup is not asked again this session.
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert!(app.startup_target.is_none());
    assert_eq!(app.room_id().as_deref(), Some("!b:example.org"));
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    pause_typing(&mut app);
    assert!(app.modal.is_none());
    assert!(!app.recovery_due);

    // Not over another popup, nor the login form: it waits for them to close.
    let (mut app, _terminal, _commands) = connected();
    app.on_event(key(KeyCode::F(2)));
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    let (mut app, _terminal, _commands) = connected();
    app.modal = Some(Modal::Login(LoginForm::default()));
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Login(_))));

    // A device that got its keys before the pause (by a verification) is not
    // asked.
    let (mut app, _terminal, _commands) = connected();
    type_text(&mut app, "hi");
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::Ready));
    pause_typing(&mut app);
    assert!(app.modal.is_none());
    // Nor is the next session, for news of the one that ended.
    type_text(&mut app, "hi");
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    pause_typing(&mut app);
    assert!(app.modal.is_none());
}

/// Nor does it open over a message that is not sent yet, however long the pause. A room given
/// on the command line does not wait for that.
#[test]
fn the_recovery_key_is_asked_for_once_the_message_is_sent() {
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    type_text(&mut app, "shall we meet at ");
    pause_typing(&mut app);
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.on_tick();
    assert!(app.modal.is_none(), "{:?}", app.modal);
    type_text(&mut app, "eight?");
    assert_eq!(app.composer.text(), "shall we meet at eight?");
    drain(&mut commands);
    app.on_event(key(KeyCode::Enter));
    assert!(app.composer.is_empty());
    let sent = drain(&mut commands);
    assert!(!sent.iter().any(|command| command == "Recover"), "{sent:?}");
    pause_typing(&mut app);
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));

    let (mut app, _terminal, _commands) = connected();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Rooms(vec![
        summary("!a:example.org", "Alpha", RoomCategory::Room, 0),
        summary("!b:example.org", "Beta", RoomCategory::Room, 0),
    ]));
    type_text(&mut app, "a draft");
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.startup_target = Some("!b:example.org".into());
    app.maybe_open_startup_target();
    assert_eq!(app.room_id().as_deref(), Some("!a:example.org"));
    app.verify.last_key = None;
    app.maybe_open_startup_target();
    assert_eq!(app.room_id().as_deref(), Some("!b:example.org"));
}

/// An Enter (or a click on Unlock) right as the popup opened by itself was meant
/// for what was there before: it sends nothing. After the guard time it does.
#[test]
fn an_enter_right_as_the_recovery_prompt_opens_sends_no_key() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    // Nobody typing: at once.
    assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    type_text(&mut app, "EsTc 1234");
    app.on_event(key(KeyCode::Enter));
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, " Unlock ");
    app.on_event(click(col + 1, row));
    assert_eq!(commands_sent(&mut commands), Vec::<String>::new());
    let Some(Modal::Recovery(form)) = &app.modal else {
        panic!("the popup closed: {:?}", app.modal);
    };
    assert!(!form.busy);
    assert_eq!(form.key.as_str(), "EsTc 1234");
    assert!(form.armed_at.is_some_and(|at| at > Instant::now()));
    // Its guard time is the set-up offer's.
    assert!(!RecoveryForm::prompted().armed());
    assert!(
        RecoveryForm::prompted()
            .armed_at
            .is_some_and(|at| at <= Instant::now() + crate::verify::GUARD)
    );

    arm_recovery(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(commands_sent(&mut commands), ["Recover"]);
    assert!(matches!(&app.modal, Some(Modal::Recovery(form)) if form.busy));
}

/// Opened by hand ("Verify this device" from the palette or the status line, with
/// no other device to ask) the popup is there at once, typing or not, and Unlock
/// counts at once: the user asked for it.
#[test]
fn the_recovery_key_popup_opened_by_hand_is_there_at_once() {
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    app.on_matrix(MatrixEvent::Security(crate::matrix::Security {
        device: crate::matrix::DeviceTrust::Unverified,
        identity: crate::matrix::Identity::Present,
        other_devices: false,
        recovery: RecoveryStatus::NeedsKey,
        ..Default::default()
    }));
    type_text(&mut app, "draft");
    assert!(app.verify.typing());
    drain(&mut commands);
    app.perform(Action::StartVerification);
    let Some(Modal::Recovery(form)) = &app.modal else {
        panic!("not opened by hand: {:?}", app.modal);
    };
    assert!(form.armed_at.is_none() && form.armed());
    type_text(&mut app, "EsTc 1234");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(commands_sent(&mut commands), ["Recover"]);
    // A "needs the key" arriving while it is open does not open a second one
    // later.
    app.on_matrix(MatrixEvent::RecoverResult(Err("bad key".into())));
    app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    pause_typing(&mut app);
    assert!(app.modal.is_none(), "{:?}", app.modal);
}

/// The worker can be a while at it (it sees to it that this device is signed): the window
/// can be closed and the app quit meanwhile, and what came of the key is told all the same.
#[test]
fn the_recovery_key_popup_can_be_closed_while_the_key_is_at_work() {
    for (result, told) in [
        (Ok(Recovered::All), "Encrypted history unlocked"),
        (Err("bad key".to_owned()), "Recovery failed: bad key"),
    ] {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::Recovery(RecoveryStatus::NeedsKey));
        app.open_modal(Modal::Recovery(RecoveryForm::default()));
        type_text(&mut app, "EsTc 1234");
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(&app.modal, Some(Modal::Recovery(form)) if form.busy));
        drain(&mut commands);
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        redraw(&mut app, &mut terminal);
        find(&terminal, "Still unlocking your encrypted history");
        app.on_matrix(MatrixEvent::RecoverResult(result));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        redraw(&mut app, &mut terminal);
        find(&terminal, told);
    }
    // Quitting from the window itself.
    let (mut app, _terminal, _commands) = connected();
    app.open_modal(Modal::Recovery(RecoveryForm::default()));
    type_text(&mut app, "EsTc 1234");
    app.on_event(key(KeyCode::Enter));
    app.on_event(key_mod(KeyCode::Char('q'), KeyModifiers::CONTROL));
    assert!(app.should_quit);
}

/// The names of the commands sent, without what they are about.
fn names_sent(commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) -> Vec<String> {
    commands_sent(commands)
        .iter()
        .map(|said| said.split('(').next().unwrap_or_default().to_owned())
        .collect()
}

/// A login under way, stopped with Esc after it had begun to be saved.
fn login_stopped_too_late() -> (App, tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>) {
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    app.perform(Action::LoginBrowser);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(names_sent(&mut commands), ["LoginBrowser", "CancelLogin"]);
    (app, commands)
}

#[test]
fn a_login_stopped_too_late_goes_on_and_says_so() {
    let (mut app, mut commands) = login_stopped_too_late();
    // The form was free for a moment, and another login asked for: the worker did not
    // take it.
    app.perform(Action::LoginBrowser);
    assert_eq!(names_sent(&mut commands), ["LoginBrowser"]);
    app.on_matrix(MatrixEvent::LoginTooLateToStop);

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    redraw(&mut app, &mut terminal);
    find(
        &terminal,
        "This login cannot be stopped any more; it is over in",
    );
    assert!(!screen_text(&terminal).contains("Esc cancel"));
    // No key and no button does anything until it is done.
    assert!(!app.has_dismissible_overlay());
    for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char('x')] {
        app.on_event(key(code));
    }
    app.perform(Action::LoginSubmit);
    app.perform(Action::LoginBrowser);
    app.perform(Action::LoginQr);
    assert!(names_sent(&mut commands).is_empty());
    redraw(&mut app, &mut terminal);
    find(
        &terminal,
        "This login cannot be stopped any more; it is over in",
    );
    let mut phone = Terminal::new(TestBackend::new(36, 23)).unwrap();
    redraw(&mut app, &mut phone);
    find(&phone, "This login cannot be stopped");
    find(&phone, "any more; it is over in a");

    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    assert!(app.modal.is_none());
    let toast = app.toast.as_ref().map(|(text, _)| text.as_str());
    assert_eq!(
        toast,
        Some("It was too late to stop: this device is logged in")
    );
}

#[test]
fn a_login_stopped_too_late_that_fails_gives_the_form_back() {
    let (mut app, mut commands) = login_stopped_too_late();
    // A login by a code asked for meanwhile is not left running unseen either.
    app.perform(Action::LoginQr);
    app.on_matrix(MatrixEvent::LoginTooLateToStop);
    assert_eq!(names_sent(&mut commands), ["LoginQr", "CancelLogin"]);
    app.on_matrix(MatrixEvent::LoginFailed("the disk is full".into()));
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("the login screen is gone");
    };
    assert!(form.busy.is_none() && form.code.is_none());
    assert_eq!(form.error.as_deref(), Some("the disk is full"));
    app.perform(Action::LoginBrowser);
    assert_eq!(names_sent(&mut commands), ["LoginBrowser"]);
}

#[test]
fn reauth_flow_keeps_identity_fixed_and_submits_reauth() {
    use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
    let (mut app, _terminal, mut commands) = connected();
    while commands.try_recv().is_ok() {}

    let pw_target = ReauthTarget {
        homeserver: "https://example.org".into(),
        user_id: "@alice:example.org".into(),
        device_id: "DEV1".into(),
        kind: ReauthKind::Password,
        client_id: None,
    };
    app.on_matrix(MatrixEvent::NeedReauth {
        target: pw_target,
        reason: "Your session expired.".into(),
    });
    assert!(matches!(app.modal, Some(Modal::Login(_))));

    // Typing goes straight to password; fixed homeserver & account stay untouched even on Tab.
    type_text(&mut app, "secretpw");
    app.on_event(key(KeyCode::Tab));
    {
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("expected Login modal");
        };
        assert!(form.is_reauth());
        assert_eq!(form.homeserver, "https://example.org");
        assert_eq!(form.username, "@alice:example.org");
        assert_eq!(form.password, "secretpw");
        assert_eq!(form.focus, crate::modal::LoginForm::PASSWORD_BUTTON);
    }
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        commands.try_recv().unwrap(),
        MatrixCmd::ReauthPassword { password } if password.as_str() == "secretpw"
    ));

    // Failure keeps re-authenticate mode open so the user can retry.
    app.on_matrix(MatrixEvent::LoginFailed("wrong password".into()));
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("expected Login modal");
    };
    assert!(form.is_reauth());
    assert_eq!(form.error.as_deref(), Some("wrong password"));

    // Browser re-auth immediately focuses the browser button and dispatches ReauthBrowser.
    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://sso.example.org".into(),
            user_id: "@alice:sso.example.org".into(),
            device_id: "DEV2".into(),
            kind: ReauthKind::Browser,
            client_id: Some("cid-1".into()),
        },
        reason: "Your session expired.".into(),
    });
    app.after_a_pause();
    type_text(&mut app, "ignored");
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        commands.try_recv().unwrap(),
        MatrixCmd::ReauthBrowser
    ));
}

/// Some apps leave the account's main key out of its recovery. The key opens the messages
/// then, and this device is still not verified: without a word the user would enter it
/// again and again.
#[test]
fn a_recovery_key_without_the_main_key_says_so() {
    for (recovered, more) in [(Recovered::All, false), (Recovered::NotTheMainKey, true)] {
        let (mut app, mut terminal, _commands) = connected();
        app.on_matrix(MatrixEvent::RecoverResult(Ok(recovered)));
        redraw(&mut app, &mut terminal);
        find(
            &terminal,
            if more {
                "Unlocked, but verify this device too"
            } else {
                "Encrypted history unlocked"
            },
        );
        let (note, _) = app.toast.as_ref().unwrap();
        assert_eq!(note.contains("does not hold your account's main key"), more);
    }
}

#[test]
fn login_and_reauth_inputs_edit_mid_text_and_place_cursor_by_click() {
    let (mut app, mut terminal, mut commands) = connected();
    let ctrl = |c: char| key_mod(KeyCode::Char(c), KeyModifiers::CONTROL);
    let ctrl_key = |code: KeyCode| key_mod(code, KeyModifiers::CONTROL);

    app.open_modal(Modal::Login(LoginForm::new(None)));
    // Clear default "matrix.org", type multi-word text + grapheme, move & edit mid-string.
    app.on_event(ctrl('u'));
    type_text(&mut app, "one two👍🏽 three");
    app.on_event(ctrl_key(KeyCode::Left)); // before "three"
    app.on_event(key(KeyCode::Left)); // after 👍🏽
    app.on_event(key(KeyCode::Backspace)); // deletes whole 👍🏽
    app.on_event(ctrl('k')); // kills " three"
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Delete)); // deletes 'o'
    app.on_event(key(KeyCode::Char('O')));
    app.on_event(alt('f')); // after "One"
    app.on_event(key(KeyCode::Char('!')));
    match &app.modal {
        Some(Modal::Login(form)) => assert_eq!(form.homeserver, "One! two"),
        other => panic!("unexpected modal: {other:?}"),
    }

    // Render and click inside homeserver value rect and password value rect.
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "One! two");
    app.on_event(click(col + 4, row));
    app.on_event(key(KeyCode::Char('?')));
    match &app.modal {
        Some(Modal::Login(form)) => assert_eq!(form.homeserver, "One!? two"),
        other => panic!("unexpected modal: {other:?}"),
    }

    // Click "Password" label (HitId::Field(2)) then type password with skin-tone emoji.
    let (pw_label_col, pw_row) = find(&terminal, "Password");
    app.on_event(click(pw_label_col, pw_row));
    type_text(&mut app, "pa👍🏽ss");
    redraw(&mut app, &mut terminal);
    // Click third bullet (column 2 -> right before 👍🏽 in 1-col-per-grapheme masking).
    let (dots_col, dots_row) = find(&terminal, "•••••");
    app.on_event(click(dots_col + 2, dots_row));
    app.on_event(key(KeyCode::Delete));
    match &app.modal {
        Some(Modal::Login(form)) => {
            assert_eq!(form.password, "pass");
            assert!(!format!("{form:?}").contains("pass"));
        }
        other => panic!("unexpected modal: {other:?}"),
    }

    // Reauth keeps fixed identity, edits password, and take_string() preserves secret redaction.
    app.on_event(key(KeyCode::Esc));
    app.open_modal(Modal::Login(LoginForm::reauth(
        crate::matrix::ReauthTarget {
            homeserver: "https://matrix.example.org".into(),
            user_id: "@me:example.org".into(),
            device_id: "DEV".into(),
            kind: crate::matrix::ReauthKind::Password,
            client_id: None,
        },
        "Session expired".into(),
    )));
    type_text(&mut app, "alpha beta");
    app.on_event(ctrl('w')); // removes "beta"
    app.on_event(key(KeyCode::Char('X')));
    app.on_event(key(KeyCode::Enter));
    let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
    assert!(sent.iter().any(|c| matches!(
        c,
        MatrixCmd::ReauthPassword { password } if password.as_str() == "alpha X"
    )));
    match &mut app.modal {
        Some(Modal::Login(form)) => {
            assert_eq!(form.password, "");
            form.busy = None;
        }
        other => panic!("unexpected modal: {other:?}"),
    }
    type_text(&mut app, "newsecret");
    match &app.modal {
        Some(Modal::Login(form)) => {
            assert_eq!(form.password, "newsecret");
            assert!(!format!("{form:?}").contains("newsecret"));
        }
        other => panic!("unexpected modal: {other:?}"),
    }
}

#[test]
fn login_typing_and_pasting_clear_error() {
    let mut app = App::demo();
    let mut form = LoginForm::new(None);
    form.set_attempt_error("Could not find or reach that homeserver.".to_owned());
    app.modal = Some(Modal::Login(form));
    app.on_event(key(KeyCode::Char('m')));
    assert!(
        matches!(&app.modal, Some(Modal::Login(form)) if form.error.is_none()),
        "typing did not clear login attempt error"
    );
    app.on_matrix(MatrixEvent::LoginFailed(
        "Could not find or reach that homeserver.".to_owned(),
    ));
    app.on_event(InputEvent::Paste("matrix.org".to_owned()));
    assert!(
        matches!(&app.modal, Some(Modal::Login(form)) if form.error.is_none()),
        "pasting did not clear login attempt error"
    );

    // NeedLogin and blocked errors remain visible when typing or pasting.
    for form in [
        LoginForm::new(Some("Session ended.".to_owned())),
        LoginForm::blocked(crate::matrix::Hold::Keyring, "Keyring locked.".to_owned()),
    ] {
        let expected = form.error.clone();
        app.modal = Some(Modal::Login(form));
        app.on_event(key(KeyCode::Char('x')));
        assert!(
            matches!(&app.modal, Some(Modal::Login(f)) if f.error == expected),
            "typing cleared non-attempt login error {expected:?}"
        );
        app.on_event(InputEvent::Paste("example.org".to_owned()));
        assert!(
            matches!(&app.modal, Some(Modal::Login(f)) if f.error == expected),
            "pasting cleared non-attempt login error {expected:?}"
        );
    }
}
