use crate::app::text_field::tests::cases::{LOGIN_PW, keys, login, secret};
use crate::app::text_field::tests::{demo, edit};
use crate::devices::KeysStage;
use crate::modal::Modal;

#[test]
fn debug_never_shows_the_text() {
    let (mut app, _commands) = demo();
    app.composer.set_text("my private draft");
    let shown = format!("{:?}", app.text_focus().unwrap());
    assert!(
        shown.contains("16 bytes") && !shown.contains("private"),
        "{shown}"
    );
    app.modal = Some(Modal::Login(login(2)));
    edit(&mut app, "hunter2", 7);
    let shown = format!("{:?}", app.text_focus().unwrap());
    // Not even its length.
    assert!(
        shown.contains("<redacted>") && !shown.contains("hunter2"),
        "{shown}"
    );
    assert!(!shown.contains('7'), "{shown}");
}

#[test]
fn account_password_uia_fields_use_login_password() {
    let (mut app, _commands) = demo();
    let mut form = crate::recovery::SetUpForm::new(false, false);
    form.step = crate::recovery::SetUpStep::Password {
        field: secret("pw"),
        rejected: false,
    };
    app.modal = keys(KeysStage::SetUp(form));
    let focus = app.text_focus().expect("KeysStage::SetUp password");
    assert_eq!(focus.kind(), LOGIN_PW);
    assert_eq!(focus.label(), "Password");
}
