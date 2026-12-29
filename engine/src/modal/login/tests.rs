use super::{LoginForm, RecoveryForm};
use crate::matrix::{ReauthKind, ReauthTarget};
use crate::modal::Modal;

#[test]
fn login_focus_cycles() {
    let mut form = LoginForm::new(None);
    assert_eq!(form.homeserver, "matrix.org");
    form.previous();
    assert_eq!(form.focus, LoginForm::CODE_BUTTON);
    assert!(form.field_mut().is_none());
    form.next();
    form.next();
    form.field_mut().unwrap().insert("a");
    assert_eq!(form.username, "a");
}

#[test]
fn reauth_form_keeps_identity_fixed_and_redacts_secrets() {
    let pw_target = ReauthTarget {
        homeserver: "https://example.org".into(),
        user_id: "@alice:example.org".into(),
        device_id: "DEV1".into(),
        kind: ReauthKind::Password,
        client_id: None,
    };
    let mut pw = LoginForm::reauth(pw_target, "Session expired".into());
    assert!(pw.is_reauth());
    assert!(pw.allows_password());
    assert!(!pw.allows_browser());
    assert_eq!(pw.focus, 2);
    // Fixed slots (Homeserver = 0, Account = 1) and Browser button = 4 cannot be focused.
    pw.focus_slot(0);
    assert_eq!(pw.focus, 2);
    pw.focus_slot(1);
    assert_eq!(pw.focus, 2);
    pw.focus_slot(LoginForm::BROWSER_BUTTON);
    assert_eq!(pw.focus, 2);
    // Typing edits only password; Tab cycles Password, Log in and Log out.
    pw.field_mut().unwrap().insert("secret_pw");
    assert!(!format!("{pw:?}").contains("secret_pw"));
    pw.next();
    assert_eq!(pw.focus, LoginForm::PASSWORD_BUTTON);
    assert!(pw.field_mut().is_none());
    pw.previous();
    assert_eq!(pw.focus, 2);
    assert_eq!(pw.homeserver, "https://example.org");
    assert_eq!(pw.username, "@alice:example.org");

    let browser_target = ReauthTarget {
        homeserver: "https://sso.example.org".into(),
        user_id: "@alice:sso.example.org".into(),
        device_id: "DEV2".into(),
        kind: ReauthKind::Browser,
        client_id: Some("cid-1".into()),
    };
    let mut br = LoginForm::reauth(browser_target, "Session expired".into());
    assert!(br.is_reauth());
    assert!(br.allows_browser());
    assert!(!br.allows_password());
    assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
    assert!(br.field_mut().is_none());
    br.focus_slot(2);
    assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
    // Its two buttons: the login, and "Log out".
    br.next();
    assert_eq!(br.focus, LoginForm::LOGOUT_BUTTON);
    br.next();
    assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
    br.previous();
    assert_eq!(br.focus, LoginForm::LOGOUT_BUTTON);
    br.previous();
    assert_eq!(br.focus, LoginForm::BROWSER_BUTTON);
}

#[test]
fn debug_output_hides_secrets() {
    let mut form = LoginForm::new(None);
    form.password.set("hunter2");
    assert!(!format!("{form:?}").contains("hunter2"));
    assert!(!format!("{:?}", form.password).contains("hunter2"));
    let mut recovery = RecoveryForm::default();
    recovery.key.set("EsTc secret");
    assert!(!format!("{:?}", recovery.key).contains("secret"));
    assert!(!format!("{:?}", Modal::Recovery(recovery)).contains("secret"));
    let command = crate::matrix::MatrixCmd::LoginPassword {
        homeserver: "example.org".into(),
        username: "alice".into(),
        password: String::from("hunter2").into(),
    };
    assert!(!format!("{command:?}").contains("hunter2"));
}
