//! The button "Paste text" in windows that ask for a password or a recovery key. The browser has
//! it, the terminal does not.

use super::*;

#[test]
fn recovery_popup_shows_paste_text_in_browser_only_and_pastes_in_gesture() {
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::modal::{Modal, RecoveryForm};
    use crate::platform::Platform;
    use crate::ui::hit::HitId;

    for (width, height) in [(100u16, 30u16), (41, 23)] {
        let mut term = App::demo();
        term.set_platform(Platform::Terminal);
        term.modal = Some(Modal::Recovery(RecoveryForm::default()));
        let screen = render(&mut term, width, height);
        assert!(
            !screen.contains("Paste text"),
            "terminal must not show Paste text at {width}x{height}:\n{screen}"
        );
        assert!(term.hits.rect_of(HitId::PasteText).is_none());

        let mut busy = App::demo();
        busy.set_platform(Platform::Browser);
        busy.modal = Some(Modal::Recovery(RecoveryForm {
            busy: true,
            ..RecoveryForm::default()
        }));
        let screen = render(&mut busy, width, height);
        assert!(
            !screen.contains("Paste text"),
            "busy browser recovery must not show Paste text at {width}x{height}:\n{screen}"
        );
        assert!(busy.hits.rect_of(HitId::PasteText).is_none());
    }

    let assert_browser_paste_row = |screen: &str| {
        let paste_line = screen
            .lines()
            .find(|line| line.contains("Paste text"))
            .expect("browser recovery must render Paste text");
        assert!(
            !paste_line.contains("Unlock") && !paste_line.contains("Later"),
            "Paste text must sit on its own row:\n{screen}"
        );
    };

    let mut wide_app = App::demo();
    wide_app.set_platform(Platform::Browser);
    wide_app.set_key_bar(false);
    wide_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
    let wide = render(&mut wide_app, 100, 30);
    assert_browser_paste_row(&wide);
    let wide_rect = wide_app
        .hits
        .rect_of(HitId::PasteText)
        .expect("Paste text hit");
    assert!(!wide_app.is_text_hit(wide_rect.x, wide_rect.y));
    insta::assert_snapshot!("browser_recovery_wide", wide);

    let mut narrow_app = App::demo();
    narrow_app.set_platform(Platform::Browser);
    narrow_app.set_key_bar(true);
    narrow_app.modal = Some(Modal::Recovery(RecoveryForm::default()));
    let narrow = render(&mut narrow_app, 41, 23);
    assert_browser_paste_row(&narrow);
    let narrow_rect = narrow_app
        .hits
        .rect_of(HitId::PasteText)
        .expect("Paste text hit");
    assert!(!narrow_app.is_text_hit(narrow_rect.x, narrow_rect.y));
    insta::assert_snapshot!("browser_recovery_narrow", narrow);

    for (app, rect) in [(&mut wide_app, wide_rect), (&mut narrow_app, narrow_rect)] {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x + 1,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        let reqs = app.take_os_requests();
        let &[crate::app::OsRequest::ReadClipboard { id }] = reqs.as_slice() else {
            panic!("expected single ReadClipboard request, got {reqs:?}");
        };
        app.on_clipboard_paste(id, "EsTx 1234 ABCD EFGH".into());
        assert_eq!(app.text_focus().unwrap().text(), "EsTx 1234 ABCD EFGH");
    }

    let mut short_app = App::demo();
    short_app.set_platform(Platform::Browser);
    short_app.set_key_bar(true);
    short_app.modal = Some(Modal::Recovery(RecoveryForm {
        error: Some("Wrong recovery key".into()),
        ..RecoveryForm::default()
    }));
    let short = render(&mut short_app, 36, 12);
    assert!(short.contains("Recovery key"), "{short}");
    assert!(short.contains("Unlock"), "{short}");
    assert!(short.contains("Wrong recovery key"), "{short}");
    assert!(short.contains("Paste text"), "{short}");
}

#[test]
fn login_popup_shows_paste_text_in_browser_password_modes_only() {
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::{ReauthKind, ReauthTarget};
    use crate::modal::{LoginForm, Modal};
    use crate::platform::Platform;
    use crate::ui::hit::HitId;

    let reauth_target = |kind| ReauthTarget {
        homeserver: "https://matrix.example.org".into(),
        user_id: "@alice:example.org".into(),
        device_id: "DEV1".into(),
        kind,
        client_id: None,
    };

    // Terminal (full + password reauth), browser busy, browser OAuth reauth: NO Paste text.
    for (platform, form) in [
        (Platform::Terminal, LoginForm::new(None)),
        (
            Platform::Terminal,
            LoginForm::reauth(reauth_target(ReauthKind::Password), "Expired".into()),
        ),
        (
            Platform::Browser,
            LoginForm {
                busy: Some("Signing in…".into()),
                ..LoginForm::new(None)
            },
        ),
        (
            Platform::Browser,
            LoginForm::reauth(reauth_target(ReauthKind::Browser), "Expired".into()),
        ),
    ] {
        for (width, height) in [(100u16, 30u16), (41, 23)] {
            let mut app = App::demo();
            app.set_platform(platform);
            app.modal = Some(Modal::Login(form.clone()));
            let screen = render(&mut app, width, height);
            assert!(
                !screen.contains("Paste text"),
                "must not show Paste text for {platform:?} at {width}x{height}:\n{screen}"
            );
            assert!(app.hits.rect_of(HitId::PasteText).is_none());
        }
    }

    // Browser full login (wide + narrow) and password reauth (wide + narrow): show Paste text.
    let mut wide_login = App::demo();
    wide_login.set_platform(Platform::Browser);
    wide_login.modal = Some(Modal::Login(LoginForm::new(None)));
    let wide_screen = render(&mut wide_login, 100, 30);
    assert!(wide_screen.contains("Paste text"), "{wide_screen}");
    let paste_rect = wide_login
        .hits
        .rect_of(HitId::PasteText)
        .expect("Paste text hit in browser login");
    assert!(!wide_login.is_text_hit(paste_rect.x, paste_rect.y));
    insta::assert_snapshot!("browser_login_wide", wide_screen);

    // Clicking Paste text while focus sits on Log in button focuses Password first and pastes there.
    if let Some(Modal::Login(form)) = &mut wide_login.modal {
        form.focus_slot(LoginForm::PASSWORD_BUTTON);
    }
    assert!(wide_login.text_focus().is_none());
    let _ = wide_login.take_os_requests();
    wide_login.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: paste_rect.x + 1,
        row: paste_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    let reqs = wide_login.take_os_requests();
    let &[crate::app::OsRequest::ReadClipboard { id }] = reqs.as_slice() else {
        panic!("expected single ReadClipboard request, got {reqs:?}");
    };
    assert!(matches!(
        &wide_login.modal,
        Some(Modal::Login(form)) if form.focus == 2
    ));
    wide_login.on_clipboard_paste(id, "hunter2".into());
    assert_eq!(wide_login.text_focus().unwrap().text(), "hunter2");

    // Clicking Paste text while Username (slot 1) is focused pastes into Username.
    if let Some(Modal::Login(form)) = &mut wide_login.modal {
        form.focus_slot(1);
    }
    wide_login.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: paste_rect.x + 1,
        row: paste_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    let reqs = wide_login.take_os_requests();
    let &[crate::app::OsRequest::ReadClipboard { id: id_user }] = reqs.as_slice() else {
        panic!("expected single ReadClipboard request, got {reqs:?}");
    };
    wide_login.on_clipboard_paste(id_user, "alice".into());
    assert_eq!(wide_login.text_focus().unwrap().text(), "alice");

    // Browser password reauth wide + narrow.
    let mut reauth = App::demo();
    reauth.set_platform(Platform::Browser);
    reauth.modal = Some(Modal::Login(LoginForm::reauth(
        reauth_target(ReauthKind::Password),
        "Your session expired.".into(),
    )));
    let reauth_wide = render(&mut reauth, 100, 30);
    assert!(reauth_wide.contains("Paste text"), "{reauth_wide}");
    assert!(reauth.hits.rect_of(HitId::PasteText).is_some());
    insta::assert_snapshot!("browser_reauth_password_wide", reauth_wide);

    reauth.set_key_bar(true);
    let reauth_narrow = render(&mut reauth, 41, 23);
    assert!(reauth_narrow.contains("Paste text"), "{reauth_narrow}");
    assert!(reauth.hits.rect_of(HitId::PasteText).is_some());
}

#[test]
fn verify_setup_popup_shows_paste_text_in_browser_only() {
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::lineedit::LineEdit;
    use crate::modal::Modal;
    use crate::platform::Platform;
    use crate::ui::hit::HitId;
    use crate::verify::VerifyPopup;

    let make_setup = || {
        let mut popup = VerifyPopup::set_up();
        popup.password = Some(LineEdit::secret());
        popup
    };

    // Terminal SetUp: NO Paste text.
    let mut term = App::demo();
    term.set_platform(Platform::Terminal);
    term.modal = Some(Modal::Verify(make_setup()));
    let term_screen = render(&mut term, 100, 30);
    assert!(!term_screen.contains("Paste text"), "{term_screen}");
    assert!(term.hits.rect_of(HitId::PasteText).is_none());

    // Browser setting_up (busy) or without password: NO Paste text.
    let mut busy = App::demo();
    busy.set_platform(Platform::Browser);
    busy.verify.setting_up = true;
    busy.modal = Some(Modal::Verify(make_setup()));
    let busy_screen = render(&mut busy, 100, 30);
    assert!(!busy_screen.contains("Paste text"), "{busy_screen}");
    assert!(busy.hits.rect_of(HitId::PasteText).is_none());

    // Browser SetUp with password (wide + narrow): shows Paste text.
    let mut wide = App::demo();
    wide.set_platform(Platform::Browser);
    wide.modal = Some(Modal::Verify(make_setup()));
    let wide_screen = render(&mut wide, 100, 30);
    assert!(wide_screen.contains("Paste text"), "{wide_screen}");
    let paste_rect = wide
        .hits
        .rect_of(HitId::PasteText)
        .expect("Paste text hit in browser Verify SetUp");
    assert!(!wide.is_text_hit(paste_rect.x, paste_rect.y));
    insta::assert_snapshot!("browser_verify_setup_wide", wide_screen);

    // Clicking Paste text while focus sits on a button focuses Password and pastes.
    assert!(wide.text_focus().is_none());
    let _ = wide.take_os_requests();
    wide.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: paste_rect.x + 1,
        row: paste_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    let reqs = wide.take_os_requests();
    let &[crate::app::OsRequest::ReadClipboard { id }] = reqs.as_slice() else {
        panic!("expected single ReadClipboard request, got {reqs:?}");
    };
    wide.on_clipboard_paste(id, "setup-secret".into());
    assert_eq!(wide.text_focus().unwrap().text(), "setup-secret");

    let mut narrow = App::demo();
    narrow.set_platform(Platform::Browser);
    narrow.set_key_bar(true);
    narrow.modal = Some(Modal::Verify(make_setup()));
    let narrow_screen = render(&mut narrow, 41, 23);
    assert!(narrow_screen.contains("Paste text"), "{narrow_screen}");
    assert!(narrow.hits.rect_of(HitId::PasteText).is_some());
    insta::assert_snapshot!("browser_verify_setup_narrow", narrow_screen);
}

#[test]
fn sessions_sign_out_popup_shows_paste_text_in_browser_password_mode_only() {
    use crate::devices::{Rename, SessionStage, SessionsPopup, SignOut};
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::lineedit::LineEdit;
    use crate::modal::Modal;
    use crate::platform::Platform;
    use crate::ui::hit::HitId;

    let sign_out_modal = |typing: bool, with_pw: bool| {
        Modal::Sessions(Box::new(SessionsPopup {
            stage: SessionStage::SignOut(SignOut {
                device_id: "DEV1".into(),
                label: "Phone".into(),
                request: (!typing).then_some(1),
                web: None,
                password: with_pw.then(LineEdit::secret),
                on_confirm: true,
                error: None,
            }),
            ..SessionsPopup::default()
        }))
    };

    // Terminal, browser Rename, browser SignOut without password, browser SignOut busy: NO Paste text.
    for (platform, modal) in [
        (Platform::Terminal, sign_out_modal(true, true)),
        (Platform::Browser, sign_out_modal(true, false)),
        (Platform::Browser, sign_out_modal(false, true)),
        (
            Platform::Browser,
            Modal::Sessions(Box::new(SessionsPopup {
                stage: SessionStage::Rename(Rename {
                    device_id: "DEV1".into(),
                    name: LineEdit::from("Phone"),
                    request: None,
                    error: None,
                }),
                ..SessionsPopup::default()
            })),
        ),
    ] {
        let mut app = App::demo();
        app.set_platform(platform);
        app.modal = Some(modal);
        let screen = render(&mut app, 100, 30);
        assert!(!screen.contains("Paste text"), "{platform:?}:\n{screen}");
        assert!(app.hits.rect_of(HitId::PasteText).is_none());
    }

    // Browser SignOut typing password: wide & narrow show Paste text and paste into password.
    let mut wide = App::demo();
    wide.set_platform(Platform::Browser);
    wide.modal = Some(sign_out_modal(true, true));
    let wide_screen = render(&mut wide, 100, 30);
    assert!(wide_screen.contains("Paste text"), "{wide_screen}");
    let paste_rect = wide
        .hits
        .rect_of(HitId::PasteText)
        .expect("Paste text hit in browser SignOut");
    assert!(!wide.is_text_hit(paste_rect.x, paste_rect.y));
    insta::assert_snapshot!("browser_sessions_sign_out_wide", wide_screen);

    let _ = wide.take_os_requests();
    wide.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: paste_rect.x + 1,
        row: paste_rect.y,
        modifiers: KeyModifiers::NONE,
    }));
    let reqs = wide.take_os_requests();
    let &[crate::app::OsRequest::ReadClipboard { id }] = reqs.as_slice() else {
        panic!("expected single ReadClipboard request, got {reqs:?}");
    };
    wide.on_clipboard_paste(id, "signout-pw".into());
    assert_eq!(wide.text_focus().unwrap().text(), "signout-pw");

    let mut narrow = App::demo();
    narrow.set_platform(Platform::Browser);
    narrow.set_key_bar(true);
    narrow.modal = Some(sign_out_modal(true, true));
    let narrow_screen = render(&mut narrow, 41, 23);
    assert!(narrow_screen.contains("Paste text"), "{narrow_screen}");
    assert!(narrow.hits.rect_of(HitId::PasteText).is_some());
    insta::assert_snapshot!("browser_sessions_sign_out_narrow", narrow_screen);
}
