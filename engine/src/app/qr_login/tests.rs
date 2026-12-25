//! The login by a code on the login screen, against a worker the tests play.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::Action;
use crate::app::devices::tests::{click, drain, find, key, screen, toast, type_text};
use crate::config::Config;
use crate::matrix::{CodeData, Hold, MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget};
use crate::platform::Platform;
use crate::time::Instant;
use crate::ui::hit::HitId;

type Window = Terminal<TestBackend>;

/// As long as what a current server gives.
fn data() -> CodeData {
    CodeData((0..118).map(|at| (at * 37 % 251) as u8).collect())
}

fn login_screen_on(
    platform: Platform,
    event: MatrixEvent,
) -> (App, Window, UnboundedReceiver<MatrixCmd>) {
    let (handle, mut commands) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), std::path::PathBuf::new(), Some(handle));
    app.set_platform(platform);
    app.on_matrix(event);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    screen(&mut app, &mut terminal);
    drain(&mut commands);
    (app, terminal, commands)
}

/// The login screen on a small window.
fn login_screen() -> (App, Window, UnboundedReceiver<MatrixCmd>) {
    login_screen_on(Platform::Terminal, MatrixEvent::NeedLogin { reason: None })
}

fn form(app: &App) -> &LoginForm {
    match &app.modal {
        Some(Modal::Login(form)) => form,
        other => panic!("no login screen: {other:?}"),
    }
}

fn step(request: u64, step: QrLoginStep) -> MatrixEvent {
    MatrixEvent::LoginQr { request, step }
}

fn ended(request: u64, end: QrLoginEnd, left: Left) -> MatrixEvent {
    step(request, QrLoginStep::Ended { end, left })
}

fn approve(request: u64) -> MatrixEvent {
    let user_code = Some("ABCD-EFGH".to_owned());
    step(request, QrLoginStep::Approve { user_code })
}

/// The login that was started, and nothing else.
fn started(commands: &mut UnboundedReceiver<MatrixCmd>) -> u64 {
    match drain(commands).as_slice() {
        [
            MatrixCmd::LoginQr {
                request,
                homeserver,
            },
        ] => {
            assert_eq!(homeserver, "matrix.org");
            *request
        }
        other => panic!("not started: {other:?}"),
    }
}

fn cancelled(commands: &mut UnboundedReceiver<MatrixCmd>) -> bool {
    match drain(commands).as_slice() {
        [] => false,
        [MatrixCmd::CancelLogin] => true,
        other => panic!("more than a cancel: {other:?}"),
    }
}

/// A login that waits for the server's code.
fn making() -> (App, Window, UnboundedReceiver<MatrixCmd>, u64) {
    let (mut app, terminal, mut commands) = login_screen();
    app.perform(Action::LoginQr);
    let request = started(&mut commands);
    (app, terminal, commands, request)
}

fn shown_step(app: &App) -> &Step {
    &app.qr_login().expect("no login by a code").step
}

/// The guard time of the step that is shown is over.
fn arm(app: &mut App) {
    let login = app.qr_login_mut().expect("no login by a code");
    login.since = Instant::now()
        .checked_sub(crate::verify::GUARD * 2)
        .expect("the clock has run that long");
}

/// What the page says, without its frame and what is beside it.
fn said(app: &mut App, terminal: &mut Window) -> String {
    let inside: String = screen(app, terminal)
        .lines()
        .flat_map(|line| line.chars().skip(7).take(67).chain([' ']))
        .map(|char| if char == '│' { ' ' } else { char })
        .collect();
    inside.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_login_screen_offers_it_by_key_and_by_mouse_and_asks_only_then() {
    let (mut app, mut terminal, mut commands) = login_screen();
    let text = screen(&mut app, &mut terminal);
    let (col, row) = find(&text, "Log in with a QR code");
    app.on_event(click(col, row));
    started(&mut commands);

    let (mut app, _, mut commands) = login_screen();
    for _ in 0..LoginForm::CODE_BUTTON {
        app.on_event(key(KeyCode::Tab));
    }
    assert_eq!(form(&app).focus, LoginForm::CODE_BUTTON);
    // Typing a server's name asks nothing.
    assert!(drain(&mut commands).is_empty());
    app.on_event(key(KeyCode::Enter));
    started(&mut commands);
    assert!(matches!(shown_step(&app), Step::Making));
}

#[test]
fn while_it_runs_no_other_login_starts_and_no_second_one() {
    let (mut app, mut terminal, mut commands, request) = making();
    app.on_matrix(step(request, QrLoginStep::Code(data())));
    screen(&mut app, &mut terminal);
    for action in [Action::LoginSubmit, Action::LoginBrowser, Action::LoginQr] {
        app.perform(action);
        assert!(drain(&mut commands).is_empty(), "{action:?}");
        assert!(app.hits.rect_of(HitId::Do(action)).is_none());
    }
    // What is typed or pasted does not land in the form behind it.
    let before = form(&app).homeserver.as_str().to_owned();
    type_text(&mut app, "x");
    app.on_event(crate::input::InputEvent::Paste("pasted".into()));
    assert_eq!(form(&app).homeserver.as_str(), before);
    assert!(matches!(shown_step(&app), Step::Code(_)));
}

#[test]
fn without_a_homeserver_or_a_worker_the_form_says_so() {
    let (mut app, mut terminal, mut commands) = login_screen();
    if let Some(Modal::Login(form)) = &mut app.modal {
        form.homeserver.set("  ");
    }
    app.perform(Action::LoginQr);
    assert!(drain(&mut commands).is_empty());
    assert_eq!(form(&app).focus, 0);
    assert!(said(&mut app, &mut terminal).contains("Enter your homeserver first"));

    let (mut app, _, mut commands) = login_screen();
    app.on_worker_crashed(true);
    app.perform(Action::LoginQr);
    assert!(drain(&mut commands).is_empty());
    assert!(form(&app).code.is_none());
    assert!(form(&app).error.is_some());
}

/// It makes a new device: not a way to log in again. The browser app cannot do it.
#[test]
fn it_is_not_offered_where_it_cannot_be_done() {
    let again = MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://example.org".into(),
            user_id: "@alice:example.org".into(),
            device_id: "DEV".into(),
            kind: ReauthKind::Browser,
            client_id: None,
        },
        reason: "expired".into(),
    };
    let newer = MatrixEvent::Blocked {
        hold: Hold::Newer,
        reason: "newer".into(),
    };
    let plain = MatrixEvent::NeedLogin { reason: None };
    for (platform, event) in [
        (Platform::Terminal, again),
        (Platform::Terminal, newer),
        (Platform::Browser, plain),
    ] {
        let (mut app, mut terminal, mut commands) = login_screen_on(platform, event);
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("QR code"), "{text}");
        for _ in 0..10 {
            app.on_event(key(KeyCode::Tab));
            assert_ne!(form(&app).focus, LoginForm::CODE_BUTTON);
        }
        app.perform(Action::LoginQr);
        assert!(drain(&mut commands).is_empty());
    }
    // A saved session that does not open is one: the login makes a new device.
    let blocked = MatrixEvent::Blocked {
        hold: Hold::Unreadable,
        reason: "broken".into(),
    };
    let (mut app, mut terminal, mut commands) = login_screen_on(Platform::Terminal, blocked);
    let text = screen(&mut app, &mut terminal);
    assert!(text.contains("Log in with a QR code"), "{text}");
    app.perform(Action::LoginQr);
    started(&mut commands);
}

#[test]
fn a_code_leads_step_by_step_straight_into_the_app() {
    let (mut app, mut terminal, mut commands, request) = making();
    // What belongs to another login is dropped.
    app.on_matrix(step(request + 1, QrLoginStep::Scanned));
    assert!(matches!(shown_step(&app), Step::Making));

    app.on_matrix(step(request, QrLoginStep::Code(data())));
    // (The code takes the whole window here.)
    let words = screen(&mut app, &mut terminal);
    for part in ["link", "of your own", "Cancel", "Esc cancel"] {
        assert!(words.contains(part), "{part} not in\n{words}");
    }

    app.on_matrix(step(request, QrLoginStep::Scanned));
    type_text(&mut app, "a4x");
    app.on_event(key(KeyCode::Enter));
    assert!(said(&mut app, &mut terminal).contains("Type both digits"));
    assert!(drain(&mut commands).is_empty());
    app.on_event(key(KeyCode::Backspace));
    app.on_event(crate::input::InputEvent::Paste("42\n".into()));
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [MatrixCmd::LoginQrDigits { request: of, digits: 42 }] if *of == request
    ));
    // Once: a second Enter sends nothing.
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty());

    app.on_matrix(approve(request));
    let words = said(&mut app, &mut terminal);
    assert!(words.contains("on the other device"), "{words}");
    assert!(words.contains("ABCD-EFGH"), "{words}");
    app.on_matrix(step(request, QrLoginStep::Keys));
    assert!(said(&mut app, &mut terminal).contains("Getting your keys"));

    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    assert!(app.modal.is_none());
    assert_eq!(toast(&app), "");
}

#[test]
fn a_page_without_a_code_to_compare_speaks_of_none() {
    let (mut app, mut terminal, _commands, request) = making();
    let user_code = None;
    app.on_matrix(step(request, QrLoginStep::Approve { user_code }));
    let words = said(&mut app, &mut terminal);
    assert!(words.contains("approve the login"), "{words}");
    assert!(!words.contains("compare"), "{words}");
}

#[test]
fn esc_stops_it_before_the_keys_and_the_form_is_back_when_the_worker_is_done() {
    let before: [fn(u64) -> Option<MatrixEvent>; 4] = [
        |_| None,
        |request| Some(step(request, QrLoginStep::Code(data()))),
        |request| Some(step(request, QrLoginStep::Scanned)),
        |request| Some(approve(request)),
    ];
    for news in before {
        let (mut app, mut terminal, mut commands, request) = making();
        if let Some(news) = news(request) {
            app.on_matrix(news);
        }
        app.on_event(key(KeyCode::Esc));
        assert!(cancelled(&mut commands));
        // Nothing starts before what was begun is undone, and Esc is sent once.
        assert!(said(&mut app, &mut terminal).contains("Stopping"));
        app.on_event(key(KeyCode::Esc));
        app.on_event(key(KeyCode::Enter));
        app.perform(Action::LoginQr);
        assert!(drain(&mut commands).is_empty());
        app.on_matrix(ended(request, QrLoginEnd::Cancelled, Left::Nothing));
        assert!(form(&app).code.is_none());
        assert!(form(&app).busy.is_none());
        assert_eq!(form(&app).homeserver.as_str(), "matrix.org");
        app.perform(Action::LoginQr);
        assert_ne!(started(&mut commands), request);
    }
}

/// It was being approved: nobody here knows what the server did.
#[test]
fn a_device_that_may_be_left_is_said_until_the_user_has_seen_it() {
    for (left, words) in [
        (Left::IfApproved, "If you approved the login"),
        (Left::Device, "could not be logged out again"),
    ] {
        let (mut app, mut terminal, mut commands, request) = making();
        app.on_matrix(approve(request));
        app.on_event(key(KeyCode::Esc));
        assert!(cancelled(&mut commands));
        app.on_matrix(ended(request, QrLoginEnd::Cancelled, left));
        let text = said(&mut app, &mut terminal);
        assert!(text.contains(words), "{text}");
        assert!(text.contains("may be left"), "{text}");
        // An Enter meant for the step before does not start a new one.
        app.on_event(key(KeyCode::Enter));
        assert!(drain(&mut commands).is_empty());
        app.on_event(key(KeyCode::Esc));
        assert!(form(&app).code.is_none());
        assert!(form(&app).busy.is_none());
    }
}

#[test]
fn with_the_device_logged_in_esc_asks_first_and_says_what_stopping_means() {
    let (mut app, mut terminal, mut commands, request) = making();
    app.on_matrix(step(request, QrLoginStep::Keys));
    app.on_event(key(KeyCode::Esc));
    assert!(drain(&mut commands).is_empty());
    let words = said(&mut app, &mut terminal);
    assert!(words.contains("logged in already"), "{words}");
    assert!(words.contains("logged out again"), "{words}");
    // Enter goes on, unless the other button is chosen; so does Esc.
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty(), "too soon after the step");
    app.on_event(key(KeyCode::Tab));
    arm(&mut app);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(shown_step(&app), Step::Keys { asked: None }));
    app.on_event(key(KeyCode::Esc));
    app.on_event(key(KeyCode::Esc));
    assert!(matches!(shown_step(&app), Step::Keys { asked: None }));
    assert!(drain(&mut commands).is_empty());

    app.on_event(key(KeyCode::Esc));
    arm(&mut app);
    app.on_event(key(KeyCode::Tab));
    app.on_event(key(KeyCode::Enter));
    assert!(cancelled(&mut commands));
    app.on_matrix(ended(request, QrLoginEnd::Cancelled, Left::Nothing));
    assert!(form(&app).code.is_none());
}

#[test]
fn a_login_that_was_complete_before_the_stop_arrived_goes_in_and_says_so() {
    let (mut app, _, mut commands, request) = making();
    app.on_matrix(approve(request));
    app.on_event(key(KeyCode::Esc));
    assert!(cancelled(&mut commands));
    app.on_matrix(step(request, QrLoginStep::Keys));
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
    assert!(app.modal.is_none());
    assert!(toast(&app).contains("too late to stop"), "{}", toast(&app));
}

#[test]
fn every_end_has_its_words_and_a_way_on() {
    for (end, words) in [
        (QrLoginEnd::Expired, "The code has expired"),
        (QrLoginEnd::WrongDigits, "Somebody else may have scanned"),
        (QrLoginEnd::NotApproved, "was not approved"),
        (QrLoginEnd::TooManyRequests, "Wait a minute"),
        (QrLoginEnd::Leftover, "store.login"),
        (QrLoginEnd::NoRoomAside, "store.previous.1"),
        (QrLoginEnd::NotSaved, "the disk or the keyring"),
        (QrLoginEnd::OtherDevice, "Nothing was kept here"),
    ] {
        let (mut app, mut terminal, mut commands, request) = making();
        app.on_matrix(ended(request, end, Left::Nothing));
        let text = said(&mut app, &mut terminal);
        assert!(text.contains(words), "{words} not in\n{text}");
        assert!(!text.contains("may be left"), "{text}");
        arm(&mut app);
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, "New code");
        app.on_event(click(col, row));
        let again = started(&mut commands);
        assert_ne!(again, request);
        // The old one's news comes too late.
        app.on_matrix(step(request, QrLoginStep::Scanned));
        assert!(matches!(shown_step(&app), Step::Making));
    }
    // Where it is not offered, the other ways are named, and the next one is ready.
    let (mut app, mut terminal, mut commands, request) = making();
    app.on_matrix(ended(request, QrLoginEnd::NotOffered, Left::Nothing));
    let text = said(&mut app, &mut terminal);
    assert!(
        text.contains("with the browser or with your password"),
        "{text}"
    );
    assert!(!text.contains("New code"), "{text}");
    arm(&mut app);
    app.on_event(key(KeyCode::Char('n')));
    assert!(drain(&mut commands).is_empty());
    app.on_event(key(KeyCode::Enter));
    assert_eq!(form(&app).focus, LoginForm::BROWSER_BUTTON);
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(
        drain(&mut commands).as_slice(),
        [MatrixCmd::LoginBrowser { .. }]
    ));
}

#[test]
fn where_there_is_no_browser_either_the_password_is_the_next_way() {
    for end in [QrLoginEnd::NotOffered, QrLoginEnd::NeedsHttps] {
        let (mut app, _terminal, _commands, request) = making();
        if let Some(Modal::Login(form)) = &mut app.modal {
            form.no_browser = Some("no browser here");
        }
        app.on_matrix(ended(request, end, Left::Nothing));
        arm(&mut app);
        app.on_event(key(KeyCode::Enter));
        assert!(form(&app).code.is_none());
        assert_eq!(form(&app).focus, LoginForm::PASSWORD_BUTTON);
    }
}

#[test]
fn a_code_too_long_to_be_shown_ends_it_once_the_worker_has_undone_it() {
    let (mut app, mut terminal, mut commands, request) = making();
    let endless = CodeData(vec![7; 4000]);
    app.on_matrix(step(request, QrLoginStep::Code(endless)));
    assert!(cancelled(&mut commands));
    assert!(matches!(shown_step(&app), Step::Stopping { .. }));
    app.on_matrix(ended(request, QrLoginEnd::Cancelled, Left::Nothing));
    assert!(said(&mut app, &mut terminal).contains("That did not work"));
}

/// The tokens went with the worker: nobody can log the device out any more, and the new
/// worker opens a login screen of its own at once.
#[test]
fn a_worker_that_is_gone_in_the_middle_leaves_the_word_that_a_device_may_be_left() {
    for (news, left) in [
        (None, false),
        (Some(approve as fn(u64) -> MatrixEvent), true),
        (Some(|request| step(request, QrLoginStep::Keys)), true),
    ] {
        let (mut app, mut terminal, _commands, request) = making();
        if let Some(news) = news {
            app.on_matrix(news(request));
        }
        app.on_worker_crashed(true);
        let (handle, _new_commands) = MatrixHandle::for_test();
        app.attach_worker(handle);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let text = said(&mut app, &mut terminal);
        assert_eq!(text.contains("may be left"), left, "{text}");
        assert_eq!(form(&app).busy.is_some(), left);
        app.on_event(key(KeyCode::Esc));
        assert!(form(&app).code.is_none());
        assert!(form(&app).busy.is_none());
    }
}

/// The step was on its way when the user stopped it, and then the worker is gone.
#[test]
fn a_step_that_comes_while_it_is_being_stopped_counts_for_what_may_be_left() {
    for (news, words) in [
        (
            approve as fn(u64) -> MatrixEvent,
            "If you approved the login",
        ),
        (
            |request| step(request, QrLoginStep::Keys),
            "could not be logged out again",
        ),
    ] {
        let (mut app, mut terminal, mut commands, request) = making();
        app.on_matrix(step(request, QrLoginStep::Scanned));
        app.on_event(key(KeyCode::Esc));
        assert!(cancelled(&mut commands));
        app.on_matrix(news(request));
        assert!(said(&mut app, &mut terminal).contains("Stopping"));
        app.on_worker_crashed(true);
        let (handle, _new_commands) = MatrixHandle::for_test();
        app.attach_worker(handle);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let text = said(&mut app, &mut terminal);
        assert!(text.contains(words), "{text}");
    }
}

/// Only the user stops it, not a stray click or a notification.
#[test]
fn a_click_beside_it_does_not_stop_it() {
    let (mut app, mut terminal, mut commands, request) = making();
    app.on_matrix(step(request, QrLoginStep::Scanned));
    screen(&mut app, &mut terminal);
    assert_eq!(app.hits.at(0, 0), Some(HitId::Backdrop));
    app.on_event(click(0, 0));
    app.on_notice_click("!room:example.org", None);
    assert!(matches!(shown_step(&app), Step::Digits(_)));
    assert!(drain(&mut commands).is_empty());
}

/// The answer of the login server, bounded and cleaned by the worker, and everything
/// else the page shows, on the smallest window it is made for.
#[test]
fn every_step_fits_a_small_window_with_its_way_out() {
    let (mut app, mut terminal, _commands, request) = making();
    let steps = [
        QrLoginStep::Code(data()),
        QrLoginStep::Scanned,
        QrLoginStep::Approve {
            user_code: Some("W".repeat(32)),
        },
        QrLoginStep::Keys,
        QrLoginStep::Ended {
            end: QrLoginEnd::Leftover,
            left: Left::Device,
        },
    ];
    for news in steps {
        app.on_matrix(step(request, news.clone()));
        let text = screen(&mut app, &mut terminal);
        assert!(text.contains("Esc"), "{news:?}:\n{text}");
        let out = app.hits.rect_of(HitId::Do(Action::Devices(Click::Cancel)));
        assert!(out.is_some_and(|out| out.width > 5), "{news:?}:\n{text}");
    }
    // The longest of them is there to its end.
    let words = said(&mut app, &mut terminal);
    assert!(words.contains("data folder yourself."), "{words}");
    assert!(
        words.contains("Sign it out from another device."),
        "{words}"
    );
}
