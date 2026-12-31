use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::action::Action;
use crate::app::App;
use crate::app::devices::tests::{
    ask_to_sign_out, click, connected, devices, drain, find, key, listed, screen, security,
    sessions, sign_out_stage, toast, type_text, with_sessions,
};
use crate::app::inventory::words_in_the_window;
use crate::devices::SessionStage;
use crate::input::KeyCode;
use crate::matrix::{
    BackupStatus, DeviceTrust, DevicesCmd, DevicesEvent, MatrixCmd, MatrixEvent, OwnKeys,
    RecoveryStatus, Security, SessionList, SessionTrust, SignOutOutcome, VerifyCmd,
};
use crate::modal::{Modal, Setting};
use crate::time::given::GivenClock;
use crate::verify::GUARD;

/// The store has this device as verified, and the server has lost its keys.
#[test]
fn this_session_is_not_called_verified_while_the_server_lacks_its_keys() {
    let (mut app, mut terminal, mut commands) = with_sessions();
    let this = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
        let text = screen(app, terminal);
        let (_, row) = find(&text, "matrix-rat on laptop");
        text.lines().nth(row.into()).unwrap().to_owned()
    };
    assert!(!this(&mut app, &mut terminal).contains("no encryption keys"));
    let mut status = security(
        DeviceTrust::Verified,
        BackupStatus::Enabled,
        RecoveryStatus::Ready,
    );
    status.own_keys = OwnKeys::Gone;
    app.on_matrix(MatrixEvent::Security(status));
    let row = this(&mut app, &mut terminal);
    assert!(row.contains("no encryption keys"), "{row}");
    let text = screen(&mut app, &mut terminal);
    find(&text, "Others cannot encrypt for this device");
    // It cannot vouch for another one either: the app says why, and asks nobody.
    drain(&mut commands);
    app.verify_session("PHONEDEVICE".to_owned(), false, SessionTrust::Unverified);
    let text = screen(&mut app, &mut terminal);
    find(&text, "Your server has lost this device's keys");
    assert!(drain(&mut commands).is_empty());
    app.modal = None;
    app.perform(Action::Setting(Setting::Sessions));
    app.on_matrix(listed(&app, Ok(sessions())));
    status.own_keys = OwnKeys::There;
    app.on_matrix(MatrixEvent::Security(status));
    assert!(!this(&mut app, &mut terminal).contains("no encryption keys"));
}

fn in_list(app: &App) -> bool {
    matches!(&app.modal, Some(Modal::Sessions(popup)) if matches!(popup.stage, SessionStage::List))
}

#[test]
fn sessions_open_from_the_settings_list_live_and_stop_watching_when_closed() {
    let clock = GivenClock::start();
    let (mut app, mut terminal, mut commands) = connected();
    app.on_event(key(KeyCode::F(2)));
    drain(&mut commands);
    // On a screen tall enough for the whole list of settings: the row is clicked.
    let mut tall = Terminal::new(TestBackend::new(100, 60)).unwrap();
    let mut text = screen(&mut app, &mut tall);
    find(&text, "Enter to view");
    // Should the list outgrow even that screen: down until the row is in sight.
    for _ in 0..40 {
        if text.contains("Sessions") {
            break;
        }
        app.on_event(key(KeyCode::Down));
        text = screen(&mut app, &mut tall);
    }
    let (col, row) = find(&text, "Sessions");
    app.on_event(click(col, row));
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [
            MatrixCmd::Devices(DevicesCmd::Watch(Some(_))),
            MatrixCmd::Devices(DevicesCmd::GrantSupport { .. })
        ]
    ));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Loading…");

    app.on_matrix(listed(&app, Ok(sessions())));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("sessions_popup", text);
    find(&text, "2 sessions are not verified.");
    find(&text, "· this device");
    find(&text, "no encryption keys");
    // Addresses only when asked for.
    assert!(!text.contains("192.0.2.7"));
    app.on_event(key(KeyCode::Char('a')));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("sessions_popup_addresses", text);
    find(&text, "last seen from 192.0.2.7");
    find(&text, "the server gives no address");
    let (col, row) = find(&text, " Hide addresses ");
    app.on_event(click(col + 1, row));
    assert!(!screen(&mut app, &mut terminal).contains("192.0.2.7"));

    // The list changes while it is open: the selection stays on its session.
    app.on_event(key(KeyCode::Down));
    let mut fewer = sessions();
    fewer.sessions.remove(2);
    fewer.sessions[1].trust = SessionTrust::Verified;
    fewer.vouched = false;
    app.on_matrix(listed(&app, Ok(fewer)));
    let text = screen(&mut app, &mut terminal);
    find(&text, "The server shows all of them as verified.");
    find(&text, "This device is not verified, so it cannot check");
    assert!(!text.contains("sessions are verified."), "{text}");
    find(&text, "› Element Android (PHONEDEVICE)");
    // A click selects, once the user has seen the new list for a moment.
    clock.pass(GUARD);
    let (col, row) = find(&text, "matrix-rat on laptop");
    app.on_event(click(col, row));
    find(&screen(&mut app, &mut terminal), "› matrix-rat on laptop");

    // An error instead of a list is shown as such.
    app.on_matrix(listed(
        &app,
        Err("Could not load the sessions: offline".into()),
    ));
    find(
        &screen(&mut app, &mut terminal),
        "Could not load the sessions: offline",
    );

    assert!(drain(&mut commands).is_empty());
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    app.on_tick();
    app.on_tick();
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [MatrixCmd::Devices(DevicesCmd::Watch(None))]
    ));
    // Opened again, nothing old is shown.
    app.perform(Action::Setting(Setting::Sessions));
    find(&screen(&mut app, &mut terminal), "Loading…");
}

/// Found on a phone (41 columns): names cut to one letter, the fourth button to "Sho",
/// and the reason beside the grey button to its first word.
#[test]
fn on_a_phone_a_session_has_its_name_and_every_button_shows_whole() {
    for (columns, rows, key_bar) in [(41, 45, true), (41, 23, true), (36, 24, false)] {
        let (mut app, _, mut commands) = with_sessions();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_key_bar(key_bar);
        app.devices.grant_support = Some(crate::matrix::GrantSupport::NeedsBrowserLogin);
        let mut phone = Terminal::new(TestBackend::new(columns, rows)).unwrap();
        let text = screen(&mut app, &mut phone);
        for whole in [
            "› matrix-rat on",
            " · this device",
            "  Element Android (PHONEDEV",
            "    verified",
            "    not verified",
            "2023-11-1",
            " Rename ",
            " Verify ",
            " Sign out ",
            " Show addresses ",
            " Add a device with a QR code ",
            " needs a login by the browser",
        ] {
            assert!(
                text.contains(whole),
                "{columns}x{rows}: {whole:?} not in\n{text}"
            );
        }
        // The row below the name belongs to its session, and every button to itself.
        let (col, row) = find(&text, "    not verified");
        app.on_event(click(col + 5, row));
        let text = screen(&mut app, &mut phone);
        find(&text, "› Element Android");
        let (col, row) = find(&text, " Show addresses ");
        app.on_event(click(col + 1, row));
        let text = screen(&mut app, &mut phone);
        find(&text, "› Element Android");
        find(&text, "    last seen from 192.0.2.7");
        let (col, row) = find(&text, " Hide addresses ");
        app.on_event(click(col + 1, row));
        // The last one is reached, whole.
        app.on_event(key(KeyCode::End));
        let text = screen(&mut app, &mut phone);
        find(&text, "› OLDDEVICE");
        find(&text, "    no encryption keys");
        find(&text, "never seen");
        drain(&mut commands);
    }
}

/// Found on a phone held sideways: the window had three rows, all for the buttons, and
/// "Sign out" was for a session nobody saw.
#[test]
fn however_short_the_window_the_selected_session_is_in_it() {
    let mut shortest = usize::MAX;
    for columns in [24, 30, 36, 41, 60, 80, 110] {
        for addresses in [false, true] {
            let (mut app, _, _commands) = with_sessions();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_key_bar(true);
            app.devices.grant_support = Some(crate::matrix::GrantSupport::NeedsBrowserLogin);
            let mut tall = Terminal::new(TestBackend::new(columns, 60)).unwrap();
            if addresses {
                app.on_event(key(KeyCode::Char('a')));
            }
            for (choose, chosen) in [(KeyCode::End, "› OLDDEVICE"), (KeyCode::Home, "› m")] {
                app.on_event(key(choose));
                find(&screen(&mut app, &mut tall), chosen);
                // Each time from the tall window, as a phone is turned.
                for rows in 6..45 {
                    let mut short = Terminal::new(TestBackend::new(columns, rows)).unwrap();
                    let text = screen(&mut app, &mut short);
                    if !text.contains(" Rename ") {
                        continue;
                    }
                    assert!(
                        text.contains(chosen),
                        "{columns}x{rows}: {chosen} not in\n{text}"
                    );
                    let window = text
                        .lines()
                        .skip_while(|line| !line.contains(" Sessions "))
                        .position(|line| line.contains(" Rename "))
                        .unwrap();
                    shortest = shortest.min(window);
                    screen(&mut app, &mut tall);
                }
            }
        }
    }
    assert!(shortest <= 3, "no short window was among them: {shortest}");
}

/// The dialogs of the same window: the field and the buttons have the rows, and who is
/// signed out is read.
#[test]
fn however_short_a_dialog_its_field_and_buttons_show() {
    let mut shortest = usize::MAX;
    let (mut app, _, mut commands) = with_sessions();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    app.on_event(key(KeyCode::Down));
    for (stage, title) in [
        ("rename", " Rename session "),
        ("sign out", " Sign out a session "),
        ("password", " Sign out a session "),
    ] {
        match stage {
            "rename" => app.on_event(key(KeyCode::Char('r'))),
            "sign out" => app.on_event(key(KeyCode::Delete)),
            _ => {
                let request = ask_to_sign_out(&mut app, &mut commands);
                app.on_matrix(devices(DevicesEvent::SignedOut {
                    request,
                    outcome: SignOutOutcome::NeedsPassword,
                }));
            }
        }
        for columns in [36, 41, 60, 80, 110] {
            for rows in 6..40 {
                let mut short = Terminal::new(TestBackend::new(columns, rows)).unwrap();
                let text = screen(&mut app, &mut short);
                if !text.contains(title) {
                    continue;
                }
                let window: Vec<&str> = text
                    .lines()
                    .skip_while(|line| !line.contains(title))
                    .collect();
                let field = (stage == "password").then_some("Password");
                for whole in ["Element", " Cancel "].into_iter().chain(field) {
                    assert!(
                        window.iter().any(|line| line.contains(whole)),
                        "{stage}, {columns}x{rows}: {whole:?} not in\n{text}"
                    );
                }
                let buttons = window.iter().position(|line| line.contains(" Cancel "));
                shortest = shortest.min(buttons.unwrap());
            }
        }
        app.on_event(key(KeyCode::Esc));
    }
    assert!(shortest <= 3, "no short window was among them: {shortest}");
}

/// In the shortest window two sessions and their buttons have the rows; the button for a
/// new session waits for more. An error is read there too.
#[test]
fn the_shortest_window_has_two_sessions_and_an_error_is_read_in_it() {
    let (mut app, _, _commands) = with_sessions();
    app.set_platform(crate::platform::Platform::Browser);
    app.devices.grant_support = Some(crate::matrix::GrantSupport::NeedsBrowserLogin);
    let (mut two, mut with_add) = (0, 0);
    for rows in 6..30 {
        let mut short = Terminal::new(TestBackend::new(110, rows)).unwrap();
        let text = screen(&mut app, &mut short);
        if !text.contains(" Rename ") {
            continue;
        }
        for whole in ["› matrix-rat on laptop", "Element Android", " Sign out "] {
            assert!(
                text.contains(whole),
                "{rows} rows: {whole:?} not in\n{text}"
            );
        }
        // The grey button never without its reason.
        let add = text.contains(" Add a device with a QR code ");
        assert_eq!(add, text.contains("needs a login by the browser"), "{text}");
        two += usize::from(!add);
        with_add += usize::from(add);
    }
    assert!(two > 0 && with_add > 0, "{two} without, {with_add} with");
    app.on_matrix(listed(&app, Err("Could not load the sessions: no".into())));
    for rows in 6..30 {
        let mut short = Terminal::new(TestBackend::new(110, rows)).unwrap();
        let text = screen(&mut app, &mut short);
        assert!(
            !text.contains(" Rename ") || text.contains("Could not load the sessions: no"),
            "{rows} rows:\n{text}"
        );
    }
}

/// The list never came, as there is no network.
#[test]
fn a_list_of_sessions_that_never_came_says_that_the_server_could_not_be_reached() {
    let whole = "Could not load the sessions: the server could not be reached";
    for (columns, rows) in [(41, 23), (80, 24)] {
        let (mut app, _, _commands) = connected();
        app.perform(Action::Setting(Setting::Sessions));
        app.on_matrix(listed(&app, Err(whole.into())));
        let mut terminal = Terminal::new(TestBackend::new(columns, rows)).unwrap();
        let text = screen(&mut app, &mut terminal);
        let words = words_in_the_window(&app, &terminal);
        assert!(words.contains(whole), "{columns} columns:\n{text}");
    }
}

/// Where the button needs no reason and has the row to itself (cut on the narrowest
/// screen), nothing is kept free below it for one.
#[test]
fn on_the_narrowest_screen_no_row_is_kept_for_a_reason_there_is_not() {
    for columns in [30, 80] {
        let (mut app, _, _commands) = with_sessions();
        app.verify.security = None;
        app.devices.grant_asked = None;
        app.devices.grant_support = Some(crate::matrix::GrantSupport::Offered);
        assert!(app.grant_refusal().is_none());
        let mut narrow = Terminal::new(TestBackend::new(columns, 45)).unwrap();
        let text = screen(&mut app, &mut narrow);
        let (_, row) = find(&text, " Add a device");
        let next = text.lines().nth(row as usize + 1).unwrap_or_default();
        assert!(next.contains('─'), "{columns} columns:\n{text}");
    }
}

#[test]
fn a_session_is_renamed_and_failures_and_late_answers_are_handled() {
    let (mut app, mut terminal, mut commands) = with_sessions();
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Char('r')));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("sessions_rename", text);
    find(&text, "Element Android");
    // An empty name is not sent.
    for _ in 0.."Element Android".len() {
        app.on_event(key(KeyCode::Backspace));
    }
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());
    find(&screen(&mut app, &mut terminal), "Enter a name.");
    type_text(&mut app, "Phone");
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    let [
        MatrixCmd::Devices(DevicesCmd::Rename {
            request,
            device_id,
            name,
        }),
    ] = sent.as_slice()
    else {
        panic!("{sent:?}");
    };
    assert_eq!(
        (device_id.as_str(), name.as_str()),
        ("PHONEDEVICE", "Phone")
    );
    find(&screen(&mut app, &mut terminal), "Renaming…");
    // Nothing is sent twice while it runs.
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());
    // An answer to some other request changes nothing here.
    app.on_matrix(devices(DevicesEvent::Renamed {
        request: request + 7,
        result: Err("late".into()),
    }));
    find(&screen(&mut app, &mut terminal), "Renaming…");
    app.on_matrix(devices(DevicesEvent::Renamed {
        request: *request,
        result: Err("Could not rename the session: no".into()),
    }));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Could not rename the session: no");
    // Try again: this time it works.
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    let [MatrixCmd::Devices(DevicesCmd::Rename { request, .. })] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    app.on_matrix(devices(DevicesEvent::Renamed {
        request: *request,
        result: Ok(()),
    }));
    assert!(in_list(&app));
    assert_eq!(toast(&app), "Session renamed");
    // This device can be renamed too.
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Char('r')));
    find(&screen(&mut app, &mut terminal), "matrix-rat on laptop");
    app.on_event(key(KeyCode::Esc));
    assert!(in_list(&app));
}

#[test]
fn signing_out_asks_first_then_for_the_password_and_never_resends_it() {
    let (mut app, mut terminal, mut commands) = with_sessions();
    // Never this device.
    app.on_event(key(KeyCode::Delete));
    assert!(in_list(&app));
    assert!(toast(&app).contains("Use Log out"), "{}", toast(&app));
    assert!(drain(&mut commands).is_empty());

    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Delete));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("sessions_sign_out_confirm", text);
    find(&text, "Sign out Element Android (PHONEDEVICE)?");
    find(&text, "can no longer be read by anyone.");
    // Enter alone says no.
    app.on_event(key(KeyCode::Enter));
    assert!(in_list(&app));
    assert!(drain(&mut commands).is_empty());

    app.on_event(key(KeyCode::Delete));
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    let [
        MatrixCmd::Devices(DevicesCmd::SignOut {
            request,
            device_id,
            password: None,
        }),
    ] = sent.as_slice()
    else {
        panic!("{sent:?}");
    };
    assert_eq!(device_id, "PHONEDEVICE");
    find(&screen(&mut app, &mut terminal), "Asking the server…");
    // Nothing more is sent while the server is asked.
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());

    app.on_matrix(devices(DevicesEvent::SignedOut {
        request: *request,
        outcome: SignOutOutcome::NeedsPassword,
    }));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("sessions_sign_out_password", text);
    find(&text, "(PHONEDEVICE): the server asks for your");
    // No password, nothing sent.
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());
    type_text(&mut app, "hunter2");
    let text = screen(&mut app, &mut terminal);
    assert!(!text.contains("hunter2"));
    assert!(!format!("{:?}", app.modal).contains("hunter2"));
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    let [
        MatrixCmd::Devices(DevicesCmd::SignOut {
            request,
            device_id,
            password: Some(password),
        }),
    ] = sent.as_slice()
    else {
        panic!("{sent:?}");
    };
    assert_eq!(
        (device_id.as_str(), password.as_str()),
        ("PHONEDEVICE", "hunter2")
    );
    assert!(!format!("{sent:?}").contains("hunter2"));
    // The popup no longer has it.
    assert!(sign_out_stage(&app).password.as_ref().unwrap().is_empty());

    // Wrong: said so, the field is back and empty, and nothing was tried again.
    app.on_matrix(devices(DevicesEvent::SignedOut {
        request: *request,
        outcome: SignOutOutcome::WrongPassword,
    }));
    assert!(drain(&mut commands).is_empty());
    let text = screen(&mut app, &mut terminal);
    find(&text, "The server did not accept that password.");
    assert!(sign_out_stage(&app).password.as_ref().unwrap().is_empty());
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());

    type_text(&mut app, "right");
    app.on_event(key(KeyCode::Enter));
    let sent = drain(&mut commands);
    let [MatrixCmd::Devices(DevicesCmd::SignOut { request, .. })] = sent.as_slice() else {
        panic!("{sent:?}");
    };
    app.on_matrix(devices(DevicesEvent::SignedOut {
        request: *request,
        outcome: SignOutOutcome::Done,
    }));
    assert!(in_list(&app));
    assert_eq!(toast(&app), "Signed out Element Android (PHONEDEVICE)");
}

#[test]
fn signing_out_without_a_password_stage_points_to_the_web_and_fakes_nothing() {
    let (mut app, mut terminal, mut commands) = with_sessions();
    let request = ask_to_sign_out(&mut app, &mut commands);
    let url = "https://account.example.org/account/?action=org.matrix.device_delete&device_id=PHONEDEVICE";
    app.on_matrix(devices(DevicesEvent::SignedOut {
        request,
        outcome: SignOutOutcome::Web {
            url: Some(url.into()),
        },
    }));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("sessions_sign_out_web", text);
    find(&text, "This server takes no password for this");
    find(&text, "https://account.example.org/account/");
    // The page opens only when chosen; Enter alone goes back.
    let _ = app.take_opened();
    let (col, row) = find(&text, " Open in browser ");
    app.on_event(click(col + 1, row));
    assert_eq!(app.take_opened(), [url.to_owned()]);
    assert!(drain(&mut commands).is_empty());
    app.on_event(key(KeyCode::Enter));
    assert!(in_list(&app));
    assert!(app.take_opened().is_empty());

    // No page either: a plain explanation, and nothing to press but Back.
    let request = ask_to_sign_out(&mut app, &mut commands);
    app.on_matrix(devices(DevicesEvent::SignedOut {
        request,
        outcome: SignOutOutcome::Web { url: None },
    }));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("sessions_sign_out_no_web", text);
    find(&text, "Nothing was changed.");
    assert!(!text.contains("Open in browser"));
    assert!(!text.contains("Password"));
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    assert!(in_list(&app));
    assert!(drain(&mut commands).is_empty());

    // A failure is shown, and asking again is possible.
    let request = ask_to_sign_out(&mut app, &mut commands);
    app.on_matrix(devices(DevicesEvent::SignedOut {
        request,
        outcome: SignOutOutcome::Failed("Could not sign the session out: offline".into()),
    }));
    let text = screen(&mut app, &mut terminal);
    find(&text, "Could not sign the session out: offline");
    find(&text, " Sign out ");
}

#[test]
fn answers_for_a_sign_out_that_was_left_are_told_but_change_nothing() {
    let (mut app, _terminal, mut commands) = with_sessions();
    let request = ask_to_sign_out(&mut app, &mut commands);
    // Left while the server is asked.
    app.on_event(key(KeyCode::Esc));
    assert!(in_list(&app));
    // The server asking for a password opens nothing.
    app.on_matrix(devices(DevicesEvent::SignedOut {
        request,
        outcome: SignOutOutcome::NeedsPassword,
    }));
    assert!(in_list(&app));
    assert_eq!(toast(&app), "");
    // Another sign-out is being confirmed: the old answer does not answer it.
    app.on_event(key(KeyCode::Delete));
    app.on_matrix(devices(DevicesEvent::SignedOut {
        request,
        outcome: SignOutOutcome::WrongPassword,
    }));
    assert!(sign_out_stage(&app).password.is_none());
    assert!(toast(&app).contains("password was not accepted"));
    app.on_matrix(devices(DevicesEvent::SignedOut {
        request,
        outcome: SignOutOutcome::Done,
    }));
    assert!(sign_out_stage(&app).request.is_none());
    assert_eq!(toast(&app), "The session was signed out");
    // With the popup closed altogether.
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    app.on_matrix(devices(DevicesEvent::SignedOut {
        request,
        outcome: SignOutOutcome::Failed("Could not sign the session out: no".into()),
    }));
    assert_eq!(toast(&app), "Could not sign the session out: no");
    assert!(app.modal.is_none());
    assert!(drain(&mut commands).is_empty());
}

#[test]
fn another_session_is_verified_only_where_that_can_work() {
    let (mut app, _terminal, mut commands) = with_sessions();
    // Without keys there is nothing to verify.
    app.on_event(key(KeyCode::End));
    app.on_event(key(KeyCode::Char('v')));
    assert!(toast(&app).contains("no encryption keys"));
    assert!(in_list(&app));
    // This device is verified, that one is not: ask it.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Char('v')));
    let sent = drain(&mut commands);
    assert!(
        matches!(
            sent.as_slice(),
            [MatrixCmd::Verification(VerifyCmd::RequestDevice { device_id })]
                if device_id == "PHONEDEVICE"
        ),
        "{sent:?}"
    );
    assert!(app.modal.is_none());

    // Both verified: they may verify each other again. That is how a session that
    // lacks the signing keys gets them.
    let (mut app, _terminal, mut commands) = with_sessions();
    let mut list = sessions();
    list.sessions[1].trust = SessionTrust::Verified;
    app.on_matrix(listed(&app, Ok(list)));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Char('v')));
    let sent = drain(&mut commands);
    assert!(
        matches!(
            sent.as_slice(),
            [MatrixCmd::Verification(VerifyCmd::RequestDevice { device_id })]
                if device_id == "PHONEDEVICE"
        ),
        "{sent:?}"
    );
    assert!(app.modal.is_none());
    app.perform(Action::Setting(Setting::Sessions));
    drain(&mut commands);
    let mut list = sessions();
    list.sessions[1].trust = SessionTrust::Verified;
    app.on_matrix(listed(&app, Ok(list)));
    app.on_event(key(KeyCode::Down));
    // This device is not verified: a verified one can vouch for it...
    app.on_matrix(MatrixEvent::Security(security(
        DeviceTrust::Unverified,
        BackupStatus::Inactive,
        RecoveryStatus::NotSetUp,
    )));
    app.on_event(key(KeyCode::Char('v')));
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [MatrixCmd::Verification(VerifyCmd::RequestDevice { .. })]
    ));
    // ...an unverified one cannot.
    app.perform(Action::Setting(Setting::Sessions));
    drain(&mut commands);
    app.on_matrix(listed(&app, Ok(sessions())));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Char('v')));
    assert!(
        toast(&app).contains("not verified itself"),
        "{}",
        toast(&app)
    );
    assert!(drain(&mut commands).is_empty());
    // On this device's own row: the usual way to verify this device.
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Char('v')));
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [MatrixCmd::Verification(VerifyCmd::Request)]
    ));

    // Verified, but without the signing keys: it cannot vouch for an unverified
    // session, and a verified one can give it the keys.
    let (mut app, _terminal, mut commands) = with_sessions();
    app.on_matrix(MatrixEvent::Security(Security {
        signing_keys: false,
        master_key: false,
        ..security(
            DeviceTrust::Verified,
            BackupStatus::Inactive,
            RecoveryStatus::NotSetUp,
        )
    }));
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Char('v')));
    assert!(
        toast(&app).contains("lacks your signing keys"),
        "{}",
        toast(&app)
    );
    assert!(drain(&mut commands).is_empty());
    let mut list = sessions();
    list.sessions[1].trust = SessionTrust::Verified;
    app.on_matrix(listed(&app, Ok(list)));
    app.on_event(key(KeyCode::Char('v')));
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [MatrixCmd::Verification(VerifyCmd::RequestDevice { .. })]
    ));
}

#[test]
fn nothing_is_called_verified_that_this_device_did_not_check() {
    let (mut app, mut terminal, _commands) = with_sessions();
    // Not verified itself: the server's word, as that, and no good news.
    let mut list = sessions();
    list.vouched = false;
    list.sessions[1].trust = SessionTrust::Verified;
    list.sessions.remove(2);
    app.on_matrix(listed(&app, Ok(list)));
    let text = screen(&mut app, &mut terminal);
    insta::assert_snapshot!("sessions_popup_unchecked", text);
    find(&text, "This device is not verified, so it cannot check");
    find(
        &text,
        "2 sessions are listed. The server shows all of them as verified.",
    );
    find(&text, "says verified");
    assert!(!text.contains("sessions are verified."), "{text}");
    // Each row gives the server's word as that.
    assert!(
        !text.replace("says verified", "").contains(" verified  "),
        "{text}"
    );
    // The list empty (whatever went wrong): no "all 0".
    for vouched in [true, false] {
        app.on_matrix(listed(
            &app,
            Ok(SessionList {
                sessions: Vec::new(),
                vouched,
            }),
        ));
        let text = screen(&mut app, &mut terminal);
        find(&text, "The server lists no sessions.");
        assert!(
            !text.contains("All 0") && !text.contains("are verified"),
            "{text}"
        );
    }
}
