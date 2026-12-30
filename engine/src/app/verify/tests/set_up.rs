//! Verification is set up for the account: with its password, or with a yes on the server's web page.

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::{click, connected, drain, find, key, redraw, set_up_popup, unverified, wait_guard};
use crate::action::Action;
use crate::app::App;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::{Identity, MatrixEvent, Security, SetUpOutcome};
use crate::verify::{Button, PopupKind};

#[test]
fn set_up_asks_for_the_password_only_when_the_server_wants_it() {
    let (mut app, mut terminal, mut commands) = connected();
    app.on_matrix(MatrixEvent::Security(Security {
        identity: Identity::Missing,
        ..unverified()
    }));
    assert_eq!(
        app.setting_value(crate::modal::Setting::Encryption),
        "not set up, Enter to set up"
    );
    app.perform(Action::StartVerification);
    assert_eq!(set_up_popup(&app).kind, PopupKind::SetUp);
    assert!(drain(&mut commands).is_empty());
    // Enter alone closes (the focus is on Close); Set up must be chosen.
    wait_guard(&mut app);
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        drain(&mut commands),
        ["Verification(SetUp(password: false))"]
    );
    // Pressing again while it runs sends nothing more.
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());

    // The server wants the password: a masked field appears, with the focus.
    app.on_matrix(MatrixEvent::CrossSigningSetUp(
        SetUpOutcome::NeedsPassword { rejected: false },
    ));
    for c in "hunter".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    app.on_event(InputEvent::Paste("2".into()));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "asks for your account password");
    find(&screen, "•••••••");
    assert!(!screen.contains("hunter"));
    assert!(!format!("{:?}", app.modal).contains("hunter"));
    wait_guard(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        drain(&mut commands),
        ["Verification(SetUp(password: true))"]
    );
    // Gone from the popup once sent.
    assert_eq!(set_up_popup(&app).password.as_deref(), Some(""));

    // Wrong: say so, let the user try again; Ctrl-U clears what was typed.
    app.on_matrix(MatrixEvent::CrossSigningSetUp(
        SetUpOutcome::NeedsPassword { rejected: true },
    ));
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "not accepted");
    app.on_event(key(KeyCode::Char('x')));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    assert_eq!(set_up_popup(&app).password.as_deref(), Some(""));
    // An empty password is not sent.
    wait_guard(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());
    app.on_event(key(KeyCode::Char('y')));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        drain(&mut commands),
        ["Verification(SetUp(password: true))"]
    );
    app.on_matrix(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done));
    assert!(app.modal.is_none());
    assert!(!app.verify.setting_up);
}

/// The popup that offers to set encryption up, once the server answered with `url`.
fn set_up_is_approved_at(app: &mut App, url: Option<&str>) {
    app.on_matrix(MatrixEvent::Security(Security {
        identity: Identity::Missing,
        ..unverified()
    }));
    app.perform(Action::StartVerification);
    wait_guard(app);
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Enter));
    app.on_matrix(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Web {
        url: url.map(str::to_owned),
    }));
}

const APPROVAL: &str = "https://account.example.org/account/?action=org.matrix.cross_signing_reset";

/// It is approved on the account's page: that is opened when asked for, and then set up is
/// tried again. No password is asked for.
#[test]
fn set_up_that_is_approved_on_a_web_page_shows_it_and_goes_on_after_it() {
    let (mut app, mut terminal, mut commands) = connected();
    set_up_is_approved_at(&mut app, Some(APPROVAL));
    assert_eq!(
        drain(&mut commands),
        ["Verification(SetUp(password: false))"]
    );
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "Approve your new encryption identity on");
    find(&screen, "https://account.example.org/account/");
    assert!(!screen.contains("assword"), "{screen}");
    assert!(!format!("{:?}", app.modal).contains("account.example"));
    // Nothing opens by itself, nor by an Enter: the focus is on Close.
    assert_eq!(set_up_popup(&app).focused(&app.verify), Some(Button::Close));
    wait_guard(&mut app);
    app.take_os_requests();
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        app.take_os_requests().as_slice(),
        [crate::app::OsRequest::Open(url)] if url == APPROVAL
    ));
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        drain(&mut commands),
        ["Verification(SetUp(password: false))"]
    );
    find(&redraw(&mut app, &mut terminal), "Setting up…");
    app.on_matrix(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Done));
    assert!(app.modal.is_none());
    // The popup was closed before the answer came.
    app.on_matrix(MatrixEvent::CrossSigningSetUp(SetUpOutcome::Web {
        url: Some(APPROVAL.into()),
    }));
    let toast = app.toast.as_ref().map(|(text, _)| text.clone());
    assert!(toast.is_some_and(|text| text.contains("account's web page")));
}

/// Neither a password nor a page: it says what can do it instead.
#[test]
fn set_up_that_matrix_rat_cannot_confirm_says_where_to_do_it() {
    let (mut app, mut terminal, mut commands) = connected();
    set_up_is_approved_at(&mut app, None);
    drain(&mut commands);
    let screen = redraw(&mut app, &mut terminal);
    find(&screen, "in another app such as Element");
    wait_guard(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert!(drain(&mut commands).is_empty());
}

/// Every word and button can be reached, however small the window.
#[test]
fn the_approval_of_a_set_up_fits_every_window() {
    let plain = |text: &str| -> String {
        // (An address breaks where the line is full.)
        text.chars().filter(char::is_ascii_alphanumeric).collect()
    };
    for (width, height) in [(80, 24), (41, 23), (41, 12), (36, 11)] {
        for (url, buttons, words) in [
            (
                Some(APPROVAL),
                &[" Open in browser ", " Try again ", " Close "][..],
                ["Approve", "cross_signing_reset"],
            ),
            (None, &[" Close "][..], ["confirmation", "Element"]),
        ] {
            let (mut app, _, _commands) = connected();
            set_up_is_approved_at(&mut app, url);
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut seen = String::new();
            for _ in 0..12 {
                let screen = redraw(&mut app, &mut terminal);
                for button in buttons {
                    assert!(screen.contains(button), "{width}x{height}: {screen}");
                }
                assert!(screen.contains("Esc"), "{width}x{height}: {screen}");
                // What the popup shows, without the room beside it.
                for line in screen.lines() {
                    let inside: Vec<&str> = line.split('│').collect();
                    seen.push_str(inside.get(inside.len() / 2).copied().unwrap_or(line));
                }
                app.on_event(key(KeyCode::PageDown));
            }
            for word in words {
                assert!(
                    plain(&seen).contains(&plain(word)),
                    "{width}x{height}: {word} in {seen}"
                );
            }
        }
    }
}

#[test]
fn verify_password_edits_mid_text_and_clicks_to_place() {
    let (mut app, mut terminal, mut commands) = connected();
    let ctrl = |c: char| InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    let ctrl_key = |code: KeyCode| InputEvent::Key(KeyEvent::new(code, KeyModifiers::CONTROL));
    let alt = |c: char| InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT));

    app.on_matrix(MatrixEvent::Security(Security {
        identity: Identity::Missing,
        ..unverified()
    }));
    app.perform(Action::StartVerification);
    wait_guard(&mut app);
    app.on_event(key(KeyCode::Left));
    app.on_event(key(KeyCode::Enter));
    let _ = drain(&mut commands);

    app.on_matrix(MatrixEvent::CrossSigningSetUp(
        SetUpOutcome::NeedsPassword { rejected: false },
    ));
    for c in "pa👍🏽word".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    let screen = redraw(&mut app, &mut terminal);
    // 7 grapheme clusters render as 7 bullets.
    let (col, row) = find(&screen, "•••••••");
    // Click 3rd bullet (index 2 -> right before 👍🏽) and Delete once -> deletes whole 👍🏽.
    app.on_event(click(col + 2, row));
    app.on_event(key(KeyCode::Delete));
    assert_eq!(set_up_popup(&app).password.as_deref(), Some("paword"));

    // Home, End, Alt-B, Ctrl-K, Ctrl-W edit inside the password field.
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Char('!')));
    app.on_event(ctrl_key(KeyCode::Right));
    app.on_event(key(KeyCode::Char('?')));
    assert_eq!(set_up_popup(&app).password.as_deref(), Some("!paword?"));
    app.on_event(alt('b'));
    app.on_event(ctrl('k'));
    assert_eq!(set_up_popup(&app).password.as_deref(), Some("!"));

    // Tab to buttons: Left/Right step buttons without changing password; clicking label refocuses field.
    app.on_event(key(KeyCode::Tab));
    assert!(!set_up_popup(&app).field_focused);
    app.on_event(key(KeyCode::Right));
    assert_eq!(set_up_popup(&app).password.as_deref(), Some("!"));
    let (lbl_col, lbl_row) = find(&screen, "Password");
    app.on_event(click(lbl_col, lbl_row));
    assert!(set_up_popup(&app).field_focused);

    // Submit consumes secret via take_string(), then retrying stays redacted in Debug.
    wait_guard(&mut app);
    app.on_event(key(KeyCode::Enter));
    let _ = drain(&mut commands);
    assert_eq!(set_up_popup(&app).password.as_deref(), Some(""));
    app.on_matrix(MatrixEvent::CrossSigningSetUp(
        SetUpOutcome::NeedsPassword { rejected: true },
    ));
    for c in "hunter99".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    assert_eq!(set_up_popup(&app).password.as_deref(), Some("hunter99"));
    assert!(!format!("{:?}", app.modal).contains("hunter99"));
}
