//! The login screen: a login by the browser, which leaves the page and comes back to it, a session
//! that needs a login again, with the way out of it, and a start that could not open the saved
//! session or found one of a newer matrix-rat. Some of this is the same in the terminal, and tested
//! in both.

use super::{key, render};
use crate::action::Action;
use crate::app::question::About;
use crate::app::{App, OsRequest};
use crate::input::KeyCode;
use crate::matrix::MatrixHandle;
use crate::modal::{LoginForm, Modal};
use crate::platform::Platform;
use crate::ui::hit::{HitId, InputTarget};

/// A login by the browser in the browser: the page goes to the account service
/// (`Navigate`, its address not shown), only while the login is under way: one given up
/// (Esc) does not leave the page. In the terminal the address opens in the desktop's
/// browser and is shown, as before.
#[test]
fn browser_login_navigates_only_while_under_way_and_logout_reloads_in_the_browser() {
    use crate::matrix::{MatrixCmd, MatrixEvent};
    let url = "https://account.example.org/authorize?client_id=x";
    for platform in [Platform::Browser, Platform::Terminal] {
        let mut app = App::demo();
        app.set_platform(platform);
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let _ = app.take_os_requests();
        app.perform(Action::LoginBrowser);
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::LoginBrowser { .. })
        ));
        app.on_matrix(MatrixEvent::BrowserLoginUrl(url.to_owned()));
        let requests = app.take_os_requests();
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("the login screen is gone");
        };
        if platform.is_browser() {
            assert_eq!(requests, [OsRequest::Navigate(url.to_owned())]);
            assert!(form.browser_url.is_none());
            assert_eq!(form.busy.as_deref(), Some("Going to the login page…"));
            assert_eq!(format!("{:?}", requests[0]), "Navigate");
            // Esc before the address came: the login is given up, and the page stays.
            key(&mut app, KeyCode::Esc);
            assert!(matches!(commands.try_recv(), Ok(MatrixCmd::CancelLogin)));
            app.on_matrix(MatrixEvent::BrowserLoginUrl(url.to_owned()));
            assert!(app.take_os_requests().is_empty());
        } else {
            assert_eq!(requests, [OsRequest::Open(url.to_owned())]);
            assert_eq!(form.browser_url.as_deref(), Some(url));
        }

        // Logged out: the browser reloads the page (its start deletes the stores).
        app.on_matrix(MatrixEvent::LoggedOut);
        let reload = app.take_os_requests().contains(&OsRequest::Reload);
        assert_eq!(reload, platform.is_browser(), "{platform:?}");
        assert_eq!(format!("{:?}", OsRequest::Reload), "Reload");
    }
}

/// A login by the browser that came back to the page's start without a session: the
/// login screen shows the homeserver typed for it again, and a login that starts again
/// by itself (`invalid_client`) is under way at once, so its address is followed.
#[test]
fn a_login_by_the_browser_that_came_back_fills_the_login_screen() {
    use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.matrix = Some(MatrixHandle::for_test().0);
    app.on_matrix(MatrixEvent::NeedLogin {
        reason: Some("The login was not completed (access_denied); try again here.".to_owned()),
    });
    app.on_matrix(MatrixEvent::BrowserLoginBack {
        homeserver: Some("example.org".to_owned()),
        again: false,
    });
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("the login screen is gone");
    };
    assert_eq!(form.homeserver.as_str(), "example.org");
    assert!(form.busy.is_none());
    assert!(form.error.is_some());

    app.on_matrix(MatrixEvent::BrowserLoginBack {
        homeserver: Some("other.example.org".to_owned()),
        again: true,
    });
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("the login screen is gone");
    };
    assert_eq!(form.homeserver.as_str(), "other.example.org");
    assert_eq!(form.busy.as_deref(), Some("Going to the login page…"));
    let _ = app.take_os_requests();
    let url = "https://account.example.org/authorize";
    app.on_matrix(MatrixEvent::BrowserLoginUrl(url.to_owned()));
    assert_eq!(
        app.take_os_requests(),
        [OsRequest::Navigate(url.to_owned())]
    );
    // Its Debug names no homeserver.
    let back = MatrixEvent::BrowserLoginBack {
        homeserver: Some("secret.example.org".to_owned()),
        again: true,
    };
    assert_eq!(
        format!("{back:?}"),
        "BrowserLoginBack(homeserver: true, again: true)"
    );

    // A login again keeps its own homeserver.
    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://matrix.example.org".to_owned(),
            user_id: "@me:example.org".to_owned(),
            device_id: "DEVICE".to_owned(),
            kind: ReauthKind::Browser,
            client_id: Some("C".to_owned()),
        },
        reason: "Log in again.".to_owned(),
    });
    app.on_matrix(MatrixEvent::BrowserLoginBack {
        homeserver: Some("example.org".to_owned()),
        again: true,
    });
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("the login screen is gone");
    };
    assert_eq!(form.homeserver.as_str(), "https://matrix.example.org");
    assert!(form.busy.is_some());
}

/// The "Log out" of the re-authenticate form deletes the stores kept from earlier
/// logins of the account too (the worker counts them right after the form's event): its
/// offer says so, as the settings' logout does.
#[test]
fn the_reauth_form_s_logout_offer_names_the_earlier_stores() {
    use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://matrix.example.org".to_owned(),
            user_id: "@me:example.org".to_owned(),
            device_id: "DEVICE".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        reason: "Log in again.".to_owned(),
    });
    app.on_matrix(MatrixEvent::Queued {
        request: None,
        queued: crate::matrix::Queued::Nothing,
        drafts: Vec::new(),
    });
    assert_eq!(app.logout_offer(), LoginForm::LOGOUT_OFFER);
    app.on_matrix(MatrixEvent::EarlierStores(2));
    key(&mut app, KeyCode::Esc);
    let (_, screen) = render(&mut app, 100, 30);
    assert!(screen.contains("Log out here?"), "{screen}");
    let offer = app.logout_offer();
    assert!(offer.starts_with(LoginForm::LOGOUT_OFFER), "{offer}");
    assert!(
        offer.ends_with("also deletes the 2 stores kept here from earlier logins of this account, with their keys."),
        "{offer}"
    );
}

/// The re-authenticate form is no dead end: "Log out" logs out of the session waiting
/// for a login again, in the browser and in the terminal. Esc shows what it loses, and
/// never moves the focus: logging out is an act of its own (Tab to it and Enter, or a
/// tap), never Esc then Enter. The login screen itself has no such button.
#[test]
fn the_reauth_form_offers_to_log_out() {
    use crate::matrix::{MatrixCmd, MatrixEvent, ReauthKind, ReauthTarget};
    for platform in [Platform::Browser, Platform::Terminal] {
        for kind in [ReauthKind::Password, ReauthKind::Browser] {
            let mut app = App::demo();
            app.set_platform(platform);
            let (handle, mut commands) = MatrixHandle::for_test();
            app.matrix = Some(handle);
            let ask = |app: &mut App| {
                app.on_matrix(MatrixEvent::NeedReauth {
                    target: ReauthTarget {
                        homeserver: "https://matrix.example.org".to_owned(),
                        user_id: "@me:example.org".to_owned(),
                        device_id: "DEVICE".to_owned(),
                        kind,
                        client_id: None,
                    },
                    reason: "Log in again.".to_owned(),
                });
                app.after_a_pause();
            };
            ask(&mut app);
            let (_, screen) = render(&mut app, 100, 30);
            assert!(screen.contains("Log out"), "{screen}");
            assert!(screen.contains("Esc log out"), "{screen}");
            assert!(!screen.contains("Log out here?"), "{screen}");
            let form = |app: &App| match &app.modal {
                Some(Modal::Login(form)) => form.clone(),
                _ => panic!("the form is gone"),
            };
            let asks = |app: &App| app.question() == Some(&About::LogoutAtLogin);
            let start = form(&app).focus;
            assert_ne!(start, LoginForm::LOGOUT_BUTTON);

            // Esc shows the offer, what it loses, and leaves the focus; Esc again takes
            // it back.
            key(&mut app, KeyCode::Esc);
            assert_eq!(form(&app).focus, start);
            assert!(asks(&app));
            let (_, screen) = render(&mut app, 100, 30);
            assert!(screen.contains("Log out here?"), "{screen}");
            assert!(screen.contains("backed up"), "{screen}");
            assert!(screen.contains("Esc back"), "{screen}");
            assert!(screen.contains("Enter continue"), "{screen}");
            key(&mut app, KeyCode::Esc);
            assert!(!asks(&app));
            assert_eq!(form(&app).focus, start);
            assert!(commands.try_recv().is_err());

            // Esc then Enter never logs out: Enter is the form's own login.
            key(&mut app, KeyCode::Esc);
            key(&mut app, KeyCode::Enter);
            let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
            assert!(
                !sent
                    .iter()
                    .any(|command| matches!(command, MatrixCmd::Logout)),
                "{platform:?}"
            );
            let Some(Modal::Login(_)) = &app.modal else {
                panic!("the form is gone");
            };

            // Tab to the button shows the offer; Enter on it logs out.
            ask(&mut app);
            while form(&app).focus != LoginForm::LOGOUT_BUTTON {
                key(&mut app, KeyCode::Tab);
                assert!(commands.try_recv().is_err());
            }
            assert!(asks(&app));
            let (_, screen) = render(&mut app, 100, 30);
            assert!(screen.contains("Log out here?"), "{screen}");
            assert!(screen.contains("Enter log out"), "{screen}");
            // Off the button the offer goes, and back on it, it shows again.
            key(&mut app, KeyCode::Tab);
            assert!(!asks(&app));
            key(&mut app, KeyCode::BackTab);
            assert!(asks(&app));
            app.is_seen();
            key(&mut app, KeyCode::Enter);
            assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Logout)));
            assert_eq!(form(&app).busy.as_deref(), Some("Logging out…"));

            // The button by mouse (its action): the offer first, then the logout.
            ask(&mut app);
            app.perform(Action::LoginLogout);
            assert!(commands.try_recv().is_err());
            assert!(asks(&app));
            app.is_seen();
            app.perform(Action::LoginLogout);
            assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Logout)));
            // After Esc showed the offer, a tap on the button is the confirmation.
            ask(&mut app);
            key(&mut app, KeyCode::Esc);
            app.is_seen();
            app.perform(Action::LoginLogout);
            assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Logout)));
            // The worker then says so, and asks for a login.
            app.on_matrix(MatrixEvent::LoggedOut);
            let reload = app.take_os_requests().contains(&OsRequest::Reload);
            assert_eq!(reload, platform.is_browser(), "{platform:?}");
        }

        // The login screen has no "Log out", and Esc there does nothing.
        let mut app = App::demo();
        app.set_platform(platform);
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let (_, screen) = render(&mut app, 100, 30);
        assert!(!screen.contains("Log out"), "{screen}");
        assert!(!screen.contains("Esc"), "{screen}");
        key(&mut app, KeyCode::Esc);
        app.perform(Action::LoginLogout);
        app.perform(Action::LoginLogout);
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("the login screen is gone");
        };
        assert!(form.busy.is_none());
        assert_eq!(app.question(), None);
        assert!(commands.try_recv().is_err());
        for _ in 0..8 {
            key(&mut app, KeyCode::Tab);
            let Some(Modal::Login(form)) = &app.modal else {
                panic!("the login screen is gone");
            };
            assert_ne!(form.focus, LoginForm::LOGOUT_BUTTON);
        }
    }
}

/// On a page on plain http elsewhere than this machine there is no login by the
/// browser: the login screen has no such button, says why, and Tab skips it. A login
/// again by the browser keeps its only button.
#[test]
fn a_page_without_browser_login_says_why() {
    let login = |offered: bool, reauth: Option<crate::matrix::ReauthKind>| {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_login_offered(offered);
        app.matrix = Some(MatrixHandle::for_test().0);
        app.on_matrix(match reauth {
            None => crate::matrix::MatrixEvent::NeedLogin { reason: None },
            Some(kind) => crate::matrix::MatrixEvent::NeedReauth {
                target: crate::matrix::ReauthTarget {
                    homeserver: "https://matrix.example.org".to_owned(),
                    user_id: "@me:example.org".to_owned(),
                    device_id: "DEVICE".to_owned(),
                    kind,
                    client_id: None,
                },
                reason: "Log in again.".to_owned(),
            },
        });
        let (_, screen) = render(&mut app, 100, 30);
        (app, screen)
    };

    let (_, offered) = login(true, None);
    assert!(offered.contains("Log in with browser"), "{offered}");
    assert!(!offered.contains("needs this page on https"), "{offered}");

    let (mut app, plain) = login(false, None);
    assert!(!plain.contains("Log in with browser"), "{plain}");
    assert!(plain.contains("needs this page on https"), "{plain}");
    for _ in 0..6 {
        key(&mut app, KeyCode::Tab);
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("the login screen is gone");
        };
        assert_ne!(form.focus, LoginForm::BROWSER_BUTTON);
        assert!(!form.allows_browser());
    }

    let (_, again) = login(false, Some(crate::matrix::ReauthKind::Browser));
    assert!(again.contains("Log in with browser"), "{again}");

    // Said together with what else the login screen says (agy L3).
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_login_offered(false);
    app.matrix = Some(MatrixHandle::for_test().0);
    app.on_matrix(crate::matrix::MatrixEvent::NeedLogin {
        reason: Some("Your session has expired. Please log in again.".to_owned()),
    });
    let (_, both) = render(&mut app, 100, 30);
    assert!(both.contains("Your session has expired"), "{both}");
    assert!(both.contains("needs this page on https"), "{both}");
    // A login again by password never shows a browser login: nothing to say why.
    let (_, again) = login(false, Some(crate::matrix::ReauthKind::Password));
    assert!(again.contains("Log in again."), "{again}");
    assert!(!again.contains("needs this page on https"), "{again}");

    // The longest note there, after "Log out" on the re-authenticate form, fits with it
    // to its last word (agy's re-review, N1).
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_login_offered(false);
    app.matrix = Some(MatrixHandle::for_test().0);
    app.on_matrix(crate::matrix::MatrixEvent::NeedLogin {
        reason: Some(crate::matrix::LOGGED_OUT_EXPIRED.to_owned()),
    });
    let (_, both) = render(&mut app, 100, 30);
    assert!(both.contains("Logged out here."), "{both}");
    assert!(both.contains("on your account."), "{both}");
    assert!(both.contains("with a password here."), "{both}");
}

/// A start that could not open the saved session (a locked keyring, say) is not its
/// end: the login screen offers "Try again" first, with the focus on it, and says that
/// a login makes a new device. Enter, or a tap on it, has the worker restore again.
#[test]
fn a_blocked_start_offers_try_again_first_and_says_a_login_makes_a_new_device() {
    use crate::matrix::{Hold, MatrixCmd, MatrixEvent};
    for platform in [Platform::Terminal, Platform::Browser] {
        let mut app = App::demo();
        app.set_platform(platform);
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.on_matrix(MatrixEvent::Blocked {
            hold: Hold::Keyring,
            reason: "System keyring is locked: no unlock. Unlock it, then try again.".into(),
        });
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        assert_eq!(form.focus, LoginForm::TRY_AGAIN_BUTTON);
        let (_, screen) = render(&mut app, 80, 24);
        assert!(screen.contains("Try again"), "{screen}");
        assert!(screen.contains("Unlock it"), "{screen}");
        assert!(screen.contains("new device"), "{screen}");
        // A login is still there, after it.
        assert!(screen.contains("Username"), "{screen}");
        assert!(app.hits.rect_of(HitId::Do(Action::LoginRetry)).is_some());
        key(&mut app, KeyCode::Enter);
        assert!(matches!(commands.try_recv(), Ok(MatrixCmd::RetryRestore)));
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        assert_eq!(form.busy.as_deref(), Some("Trying again…"));
        // Once more is nothing while it runs.
        app.perform(Action::LoginRetry);
        assert!(commands.try_recv().is_err());
        // Nor does Esc stop it, nor say it would: what comes of it replaces the form.
        let (_, screen) = render(&mut app, 80, 24);
        assert!(!screen.contains("Esc cancel"), "{screen}");
        key(&mut app, KeyCode::Esc);
        assert!(commands.try_recv().is_err());
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        assert!(form.retrying());
        // Tab reaches the login after it, and back.
        app.on_matrix(MatrixEvent::Blocked {
            hold: Hold::Unreadable,
            reason: "Could not open local encrypted store.".into(),
        });
        app.after_a_pause();
        key(&mut app, KeyCode::Tab);
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        assert_eq!(form.focus, 0);
    }
    // A login screen that is not after a blocked start has no "Try again".
    let mut app = App::demo();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    let (_, screen) = render(&mut app, 80, 24);
    assert!(!screen.contains("Try again"), "{screen}");
    app.perform(Action::LoginRetry);
    assert!(commands.try_recv().is_err());
}

/// The login screen after a blocked start on a narrow phone: the button that does not
/// fit after "Try again" and "Log in" goes under them, whole; on a short screen the
/// login by the browser is shown while it has the focus, never focused unseen.
#[test]
fn a_blocked_start_shows_every_button_whole_and_each_one_focused() {
    use crate::matrix::{Hold, MatrixEvent};
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.on_matrix(MatrixEvent::Blocked {
        hold: Hold::Unreadable,
        reason: "Could not open local encrypted store.".into(),
    });
    let (_, screen) = render(&mut app, 40, 30);
    let retry = app.hits.rect_of(HitId::Do(Action::LoginRetry)).unwrap();
    let login = app.hits.rect_of(HitId::Do(Action::LoginSubmit)).unwrap();
    let browser = app.hits.rect_of(HitId::Do(Action::LoginBrowser)).unwrap();
    assert_eq!(login.y, retry.y, "{screen}");
    assert!(browser.y > retry.y, "{screen}");
    assert_eq!(usize::from(browser.width), " Log in with browser ".len());
    assert!(screen.contains("Log in with browser"), "{screen}");
    // Short: Tab through every button; the focused one is always drawn.
    let mut focused = std::collections::BTreeSet::new();
    for _ in 0..9 {
        key(&mut app, KeyCode::Tab);
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        let focus = form.focus;
        render(&mut app, 60, 10);
        let shown = match focus {
            LoginForm::TRY_AGAIN_BUTTON => app.hits.rect_of(HitId::Do(Action::LoginRetry)),
            LoginForm::PASSWORD_BUTTON => app.hits.rect_of(HitId::Do(Action::LoginSubmit)),
            LoginForm::BROWSER_BUTTON => app.hits.rect_of(HitId::Do(Action::LoginBrowser)),
            LoginForm::CODE_BUTTON => app.hits.rect_of(HitId::Do(Action::LoginQr)),
            field => app.hits.rect_of(HitId::Input(InputTarget::Login(field))),
        };
        assert!(shown.is_some(), "the focus {focus} is not shown");
        focused.insert(focus);
    }
    for button in [LoginForm::BROWSER_BUTTON, LoginForm::CODE_BUTTON] {
        assert!(focused.contains(&button), "{button} is never focused");
    }
}

/// A profile a newer matrix-rat wrote: no login is offered (it would set that session
/// aside), only "Try again", and what to start instead.
#[test]
fn a_profile_of_a_newer_matrix_rat_offers_no_login() {
    use crate::matrix::{Hold, MatrixCmd, MatrixEvent};
    let mut app = App::demo();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.on_matrix(MatrixEvent::Blocked {
        hold: Hold::Newer,
        reason: "This profile was last used by matrix-rat 9.0.0.".into(),
    });
    let (_, screen) = render(&mut app, 80, 24);
    assert!(screen.contains("Try again"), "{screen}");
    assert!(screen.contains("at least as new"), "{screen}");
    assert!(!screen.contains("Username"), "{screen}");
    assert!(!screen.contains("Log in with browser"), "{screen}");
    assert!(app.hits.rect_of(HitId::Do(Action::LoginSubmit)).is_none());
    for step in [KeyCode::Tab, KeyCode::BackTab] {
        key(&mut app, step);
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        assert_eq!(form.focus, LoginForm::TRY_AGAIN_BUTTON);
    }
    app.perform(Action::LoginSubmit);
    app.perform(Action::LoginBrowser);
    assert!(commands.try_recv().is_err());
    key(&mut app, KeyCode::Enter);
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::RetryRestore)));
    // Small screens too.
    app.on_matrix(MatrixEvent::Blocked {
        hold: Hold::Newer,
        reason: "This profile was last used by matrix-rat 9.0.0.".into(),
    });
    let (_, screen) = render(&mut app, 41, 8);
    assert!(screen.contains("Try again"), "{screen}");
    // Where a login by the browser cannot be offered, why is not said: there is none.
    app.set_browser_login_offered(false);
    app.on_matrix(MatrixEvent::Blocked {
        hold: Hold::Newer,
        reason: "This profile was last used by matrix-rat 9.0.0.".into(),
    });
    let (_, screen) = render(&mut app, 80, 24);
    assert!(!screen.contains("needs this page on https"), "{screen}");
}
