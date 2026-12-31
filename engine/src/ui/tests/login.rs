//! The login: the form, what it says of a homeserver on plain http, and logging in once more to the
//! same account.

use super::*;

#[test]
fn login_form() {
    let mut app = App::demo();
    app.rooms.clear();
    app.on_matrix(crate::matrix::MatrixEvent::NeedLogin { reason: None });
    insta::assert_snapshot!(render(&mut app, 100, 30));
}

/// The login screen with `homeserver` typed, as drawn.
fn login_with(homeserver: &str, platform: crate::platform::Platform, size: (u16, u16)) -> String {
    use crate::modal::Modal;
    let mut app = App::demo();
    app.set_platform(platform);
    app.rooms.clear();
    app.on_matrix(crate::matrix::MatrixEvent::NeedLogin { reason: None });
    let Some(Modal::Login(form)) = &mut app.modal else {
        panic!("no login screen");
    };
    form.homeserver = crate::lineedit::LineEdit::from(homeserver.to_owned());
    render(&mut app, size.0, size.1)
}

#[test]
fn a_homeserver_on_plain_http_elsewhere_is_said_to_let_others_read_the_password() {
    use crate::platform::Platform::Terminal;
    let long = "http:// lets others read your password and who you write to.";
    let short = "Others can read your password.";
    for (size, said) in [
        ((100, 30), long),
        ((80, 24), long),
        ((41, 24), short),
        ((36, 24), short),
        // No room for the whole form: said where a note goes.
        ((80, 12), long),
        ((41, 14), short),
    ] {
        for typed in ["http://matrix.example.org", " HTTP://192.0.2.7:8008/ "] {
            let screen = login_with(typed, Terminal, size);
            assert!(screen.contains(said), "{size:?} {typed}\n{screen}");
            assert!(screen.contains("Password"), "{size:?}\n{screen}");
            assert!(screen.contains("Log in"), "{size:?}\n{screen}");
        }
    }
    // Nothing else moves for it.
    let without = login_with("https://matrix.example.org", Terminal, (80, 24));
    let with = login_with("http://matrix.example.org", Terminal, (80, 24));
    let differ = without.lines().zip(with.lines()).filter(|(a, b)| a != b);
    assert_eq!(differ.count(), 2, "{with}");
}

#[test]
fn a_homeserver_on_https_or_this_machine_has_no_line_about_http() {
    use crate::platform::Platform::{Browser, Terminal};
    for typed in [
        "",
        "matrix.org",
        "https://matrix.example.org",
        "http://localhost:8008",
        "http://127.0.0.1:8008",
        "http://[::1]:8008",
        "http://",
        "http",
    ] {
        for platform in [Terminal, Browser] {
            for size in [(80, 24), (41, 24), (80, 12)] {
                let screen = login_with(typed, platform, size);
                assert!(!screen.contains("thers"), "{typed}\n{screen}");
                assert!(!screen.contains("https:// server"), "{typed}\n{screen}");
            }
        }
    }
}

/// The page's content security policy lets no request to a server on plain http out
/// (`web/index.html`), so there the line says that. A page that came over plain http
/// itself may have its server beside it.
#[test]
fn the_browser_app_says_that_it_reaches_no_homeserver_on_plain_http() {
    use crate::platform::Platform::Browser;
    for (size, said) in [
        ((80, 24), "The browser app can only reach https:// servers."),
        ((41, 24), "Needs an https:// server."),
    ] {
        let screen = login_with("http://matrix.example.org", Browser, size);
        assert!(screen.contains(said), "{screen}");
        assert!(!screen.contains("read your password"), "{screen}");
    }

    let mut app = App::demo();
    app.set_platform(Browser);
    app.set_browser_login_offered(false);
    app.on_matrix(crate::matrix::MatrixEvent::NeedLogin { reason: None });
    let Some(crate::modal::Modal::Login(form)) = &mut app.modal else {
        panic!("no login screen");
    };
    form.homeserver = crate::lineedit::LineEdit::from("http://matrix.example.org".to_owned());
    let screen = render(&mut app, 80, 24);
    assert!(
        screen.contains("lets others read your password"),
        "{screen}"
    );
}

#[test]
fn a_login_again_on_plain_http_has_the_line_of_the_login_screen() {
    use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
    use crate::platform::Platform::{self, Browser, Terminal};
    let again = |homeserver: &str, kind, platform: Platform, size: (u16, u16)| {
        let mut app = App::demo();
        app.set_platform(platform);
        app.rooms.clear();
        app.on_matrix(MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: homeserver.into(),
                user_id: "@alice:example.org".into(),
                device_id: "DEV1".into(),
                kind,
                client_id: None,
            },
            reason: "Session expired; log in again to keep this device.".into(),
        });
        render(&mut app, size.0, size.1)
    };
    let long = "http:// lets others read your password and who you write to.";
    let short = "Others can read your password.";
    for kind in [ReauthKind::Password, ReauthKind::Browser] {
        for (size, said) in [
            ((100, 30), long),
            ((80, 24), long),
            ((41, 24), short),
            ((36, 24), short),
            ((80, 12), long),
        ] {
            // (A page that has a session there came over plain http itself.)
            for platform in [Terminal, Browser] {
                let screen = again("http://192.0.2.7:8008/", kind, platform, size);
                assert!(screen.contains(said), "{size:?} {kind:?}\n{screen}");
                assert!(screen.contains("@alice"), "{size:?}\n{screen}");
                assert!(screen.contains("Log in"), "{size:?}\n{screen}");
            }
        }
        for safe in ["https://matrix.example.org/", "http://127.0.0.1:8008/"] {
            let screen = again(safe, kind, Terminal, (80, 24));
            assert!(!screen.contains("thers"), "{safe}\n{screen}");
        }
        // Nothing else moves for it.
        let without = again("https://matrix.example.org/", kind, Terminal, (80, 24));
        let with = again("http://matrix.example.org/", kind, Terminal, (80, 24));
        let differ = without.lines().zip(with.lines()).filter(|(a, b)| a != b);
        assert_eq!(differ.count(), 2, "{with}");
    }
}

#[test]
fn reauth_login_modes_render_fixed_identity() {
    use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
    let mut app = App::demo();
    app.rooms.clear();

    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:example.org".into(),
            device_id: "DEV1".into(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        reason: "Session expired; log in again to keep this device.".into(),
    });
    app.on_matrix(MatrixEvent::Queued {
        request: None,
        queued: crate::matrix::Queued::Nothing,
        drafts: Vec::new(),
    });
    let rendered_pw = render(&mut app, 100, 30);
    insta::assert_snapshot!("reauth_form", rendered_pw);
    assert!(rendered_pw.contains("Re-authenticate session"));
    assert!(rendered_pw.contains("https://example.org"));
    assert!(rendered_pw.contains("@alice:example.org"));
    assert!(rendered_pw.contains("Password"));
    assert!(rendered_pw.contains("Log in"));
    assert!(!rendered_pw.contains("Log in with browser"));
    // Esc shows the offer to log out, which says what it loses; the focus stays. (The demo
    // itself has nothing to log out of.)
    let (handle, _commands) = crate::matrix::MatrixHandle::for_test();
    app.connect_for_test(handle);
    app.on_event(key(KeyCode::Esc));
    insta::assert_snapshot!("reauth_form_offers_logout", render(&mut app, 100, 30));

    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://sso.example.org".into(),
            user_id: "@alice:sso.example.org".into(),
            device_id: "DEV2".into(),
            kind: ReauthKind::Browser,
            client_id: Some("cid".into()),
        },
        reason: "Session expired; approve in browser to keep this device.".into(),
    });
    let rendered_br = render(&mut app, 100, 30);
    assert!(rendered_br.contains("Re-authenticate session"));
    assert!(rendered_br.contains("@alice:sso.example.org"));
    assert!(rendered_br.contains("Log in with browser"));
    assert!(!rendered_br.contains("Password"));
}
