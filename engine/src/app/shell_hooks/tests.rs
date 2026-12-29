use crate::action::Pane;
use crate::app::{App, question};
use crate::modal::{LoginForm, Modal};

#[test]
fn has_dismissible_overlay_tracks_overlays_and_excludes_idle_login() {
    let mut app = App::demo();
    assert!(!app.has_dismissible_overlay());

    // Help counts as dismissible.
    app.help_open = true;
    assert!(app.has_dismissible_overlay());
    app.help_open = false;
    assert!(!app.has_dismissible_overlay());

    // Toast modal counts as dismissible.
    app.open_modal(Modal::Toast(crate::modal::ToastPopup::new("hello")));
    assert!(app.has_dismissible_overlay());
    app.close_modal();
    assert!(!app.has_dismissible_overlay());

    // Idle login screen is not dismissible (Android Back leaves the tab normally).
    app.open_modal(Modal::Login(LoginForm::new(None)));
    assert!(!app.has_dismissible_overlay());

    // Reauth logout offer or in-flight login IS dismissible so Back cancels it.
    let target = crate::matrix::ReauthTarget {
        homeserver: "https://example.org".into(),
        user_id: "@me:example.org".into(),
        device_id: "DEVICE".into(),
        kind: crate::matrix::ReauthKind::Password,
        client_id: None,
    };
    app.open_modal(Modal::Login(LoginForm::reauth(target, String::new())));
    assert!(!app.has_dismissible_overlay());
    app.set_window_asks(Some(question::About::LogoutAtLogin));
    assert!(app.has_dismissible_overlay());

    let mut busy = LoginForm::new(None);
    busy.busy = Some("Signing in…".to_owned());
    app.open_modal(Modal::Login(busy));
    assert!(app.has_dismissible_overlay());

    // Composer completion popup counts as dismissible.
    app.modal = None;
    app.focus = Pane::Composer;
    app.complete.active = Some(crate::complete::Completion {
        kind: crate::complete::Kind::Command,
        range: 0..1,
        items: vec![],
        selected: 0,
    });
    assert!(app.has_dismissible_overlay());
}
