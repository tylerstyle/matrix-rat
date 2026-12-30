//! A session that has ended waits on the login screen to be logged in again. From there the user
//! can give it up, too, and what that loses is asked about like in the settings (`log_out.rs`):
//! with the form beside it, which takes the question back as soon as it is used.

use super::log_out::{logs_out, turn_to};
use super::{
    SIZES, Screen, click, click_on, hears, hold_enter, press, press_and_see, words_in_window,
};
use crate::action::Action;
use crate::app::question::About;
use crate::app::{OsRequest, SelectedText};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind, ShellCommand,
};
use crate::matrix::{MatrixCmd, MatrixEvent, Queued};
use crate::modal::{LoginForm, Modal};
use crate::platform::Platform;
use crate::time::given::GivenClock;
use crate::ui::hit::{HitId, InputTarget};
use crate::verify::GUARD;

/// "Log out" on the form of an account that has to sign in again: what is kept here goes with
/// it, and the second one of a double tap does not do that.
#[test]
fn a_second_tap_on_log_out_at_the_login_logs_out_but_not_right_after_the_first() {
    let mut seen = 0;
    for size in SIZES {
        let mut screen = Screen::open(size, "extra: login reauth password", |app| {
            app.set_window_asks(None);
        });
        // (What is said there moves the button: it is looked for anew.)
        let button = |screen: &Screen| {
            let at = screen.app.hits.rect_of(HitId::Do(Action::LoginLogout))?;
            Some((at.x, at.y))
        };
        let Some(at) = button(&screen) else { continue };
        screen.tap(at);
        let Some(at) = button(&screen) else { continue };
        seen += 1;
        let out = |screen: &mut Screen| {
            let sent = screen.sent();
            sent.iter().any(|sent| matches!(sent, MatrixCmd::Logout))
        };
        assert!(screen.app.asks_again().is_some(), "{}", screen.text());
        screen.app.click_right_after();
        screen.tap(at);
        assert!(!out(&mut screen), "{size:?}");
        assert!(screen.app.asks_again().is_some(), "{}", screen.text());
        screen.app.clicks_apart();
        screen.tap(at);
        assert!(out(&mut screen), "{size:?}\n{}", screen.text());
    }
    assert!(seen > SIZES.len() / 2, "{seen}");
}

/// "Log out" on the form of an account that has to sign in again asks first: Enter that stays
/// down there does not log out.
#[test]
fn an_enter_that_is_held_down_on_log_out_at_the_login_only_asks() {
    let clock = GivenClock::start();
    let mut screen = Screen::open((80, 24), "extra: login reauth password", |app| {
        let Some(Modal::Login(form)) = &mut app.modal else {
            panic!("login");
        };
        form.focus = LoginForm::LOGOUT_BUTTON;
        app.set_window_asks(None);
    });
    let offered = |screen: &Screen| screen.app.window_asks() == Some(About::LogoutAtLogin);
    let logs_out = |sent: &[MatrixCmd]| sent.iter().any(|sent| matches!(sent, MatrixCmd::Logout));
    screen.key(KeyCode::Enter);
    hold_enter(&mut screen, &clock, KeyEventKind::Repeat);
    let sent = screen.sent();
    assert!(!logs_out(&sent), "{sent:?}");
    assert!(offered(&screen), "{}", screen.text());
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(logs_out(&sent), "{sent:?}\n{}", screen.text());
}

/// The windows to log in to a session again: with its password, or in the browser.
pub(super) const LOGIN_AGAIN: [&str; 2] = [
    "extra: login reauth password",
    "extra: login reauth browser",
];

/// One of them, where so many stores of earlier logins go with a logout.
pub(super) fn login_again(window: &str, stores: usize) -> Screen {
    login_again_on(Platform::Browser, window, stores)
}

fn login_again_on(platform: Platform, window: &str, stores: usize) -> Screen {
    let mut screen = Screen::on(platform, (80, 24)).with(window, |_| {});
    screen.app.on_matrix(MatrixEvent::EarlierStores(stores));
    screen.draw();
    screen.sent();
    screen
}

/// At the login it is asked by Esc, which leaves the focus where it is, by going on to "Log
/// out" or by pressing it. Everywhere the words are there in full or in short, never cut, and
/// "Log out" with them; one press on it is the answer then, and nowhere else.
#[test]
fn the_login_asks_with_all_that_is_lost_and_with_log_out_beside_it() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum By {
        Esc,
        Tab,
        Press,
    }
    let button = HitId::Do(Action::LoginLogout);
    let named = [((100, 8), false), ((100, 14), false), ((41, 12), true)];
    let sizes = [22, 30, 41, 60, 80, 100]
        .into_iter()
        .flat_map(|width| (5..=16).map(move |height| (width, height)));
    let (mut in_full, mut in_short, mut not) = (0, 0, 0);
    let none = Queued::Nothing;
    for size in sizes {
        for bar in [false, true] {
            // (In the browser it has a "Paste text", too.)
            for (platform, window) in [Platform::Browser, Platform::Terminal]
                .into_iter()
                .flat_map(|platform| LOGIN_AGAIN.map(|window| (platform, window)))
            {
                for (stores, drafts, queued) in [
                    Queued::Nothing,
                    Queued::Something(1),
                    Queued::Something(12),
                    Queued::Unknown,
                ]
                .into_iter()
                .flat_map(|queued| {
                    [
                        (0, 0, queued),
                        (2, 0, queued),
                        (0, 12, queued),
                        (2, 12, queued),
                    ]
                }) {
                    for by in [By::Esc, By::Tab, By::Press] {
                        let mut screen = login_again_on(platform, window, stores);
                        hears(&mut screen.app, queued, drafts);
                        turn_to(&mut screen, size, bar);
                        match by {
                            By::Esc => screen.key(KeyCode::Esc),
                            By::Tab => screen.key(KeyCode::BackTab),
                            By::Press => {
                                screen.app.perform(Action::LoginLogout);
                                screen.draw();
                            }
                        }
                        let what = format!(
                            "{size:?}, key bar: {bar}, {platform:?}, {window}, {stores}, \
                             {:?}, {by:?}\n{}",
                            screen.app.logout_offer_in_short(),
                            screen.text()
                        );
                        let Some(Modal::Login(form)) = &screen.app.modal else {
                            panic!("{what}");
                        };
                        let on_it = form.focus == LoginForm::LOGOUT_BUTTON;
                        assert_eq!(on_it, by != By::Esc, "{what}");
                        assert!(!logs_out(&screen.sent()), "{what}");
                        let words = words_in_window(&screen);
                        if screen.app.question().is_none() {
                            not += 1;
                            assert!(!words.contains("Log out here?"), "{what}");
                            // (Asked by Esc, the focus stays where it was, in a row of its own.
                            // The low window then has no room for a message or a draft and the
                            // stores, nor for the one or the other alone below a password.)
                            let too_much = size == (41, 12)
                                && (queued != none || drafts > 0)
                                && (stores > 0 || window.ends_with("password"))
                                && by == By::Esc;
                            assert!(too_much || !named.contains(&(size, bar)), "{what}");
                            screen.key(KeyCode::Enter);
                            assert!(!logs_out(&screen.sent()), "{what}");
                            continue;
                        }
                        let says = [
                            screen.app.logout_offer(),
                            screen.app.logout_offer_in_short(),
                        ]
                        .map(|offer| words.contains(&offer));
                        match says {
                            [true, false] => in_full += 1,
                            [false, true] => in_short += 1,
                            _ => panic!("{says:?} {what}"),
                        }
                        let old = words.contains("2 stores") || words.contains("2 old stores");
                        assert_eq!(old, stores == 2, "{what}");
                        assert_eq!(words.contains("12 drafts"), drafts > 0, "{what}");
                        let waits = ["sent yet", " unsent", "maybe more"];
                        let waits = waits.iter().any(|it| words.contains(it));
                        // (In full, drafts are "not sent yet" as well.)
                        assert!(waits == (queued != none) || drafts > 0, "{what}");
                        let at = screen.app.hits.rect_of(button);
                        let at = at.unwrap_or_else(|| panic!("no button: {what}"));
                        let label: String = (at.left()..at.right())
                            .map(|x| screen.terminal.backend().buffer()[(x, at.y)].symbol())
                            .collect();
                        assert_eq!(label, " Log out ", "{what}");
                        match by {
                            By::Esc => screen.tap((at.x + 1, at.y)),
                            By::Tab | By::Press => screen.key(KeyCode::Enter),
                        }
                        assert!(logs_out(&screen.sent()), "{what}");
                    }
                }
            }
        }
    }
    let counted = [in_full, in_short, not];
    assert!(counted.iter().all(|count| *count > 50), "{counted:?}");
}

/// On a phone with its keyboard open two rows are left for all that is lost. With the saved messages
/// it still has room, in words that are not cut, and "Log out" stands beside it.
#[test]
fn the_login_on_a_low_phone_names_the_saved_messages_with_all_else() {
    for window in LOGIN_AGAIN {
        for (saved, stores, drafts, queued) in [1, 12, 500].into_iter().flat_map(|saved| {
            [
                (saved, 0, 0, Queued::Nothing),
                (saved, 2, 0, Queued::Nothing),
                (saved, 0, 12, Queued::Nothing),
                (saved, 2, 12, Queued::Something(12)),
                (saved, 2, 12, Queued::Unknown),
            ]
        }) {
            let mut screen = login_again(window, stores);
            hears(&mut screen.app, queued, drafts);
            screen.app.bookmarks.at_login = saved;
            turn_to(&mut screen, (41, 12), true);
            screen.app.perform(Action::LoginLogout);
            screen.draw();
            let short = screen.app.logout_offer_in_short();
            let what = format!("{window}: {short}\n{}", screen.text());
            assert!(short.contains(&format!("{saved} saved")), "{what}");
            let words = words_in_window(&screen);
            let full = screen.app.logout_offer();
            assert!(words.contains(&short) || words.contains(&full), "{what}");
            let button = HitId::Do(Action::LoginLogout);
            assert!(screen.app.hits.rect_of(button).is_some(), "{what}");
            screen.key(KeyCode::Enter);
            assert!(logs_out(&screen.sent()), "{what}");
        }
    }
}

/// Esc asks and takes it back; going on from "Log out", or to a field by a click, ends it, too.
/// What nobody has seen yet is not answered.
#[test]
fn the_login_s_question_goes_with_the_focus_and_waits_to_be_seen() {
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let on = KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE);
    let off = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let asks = |screen: &Screen| screen.app.question().is_some();
    let mut screen = login_again(LOGIN_AGAIN[0], 0);
    press_and_see(&mut screen, esc);
    assert!(asks(&screen));
    press_and_see(&mut screen, esc);
    assert!(!asks(&screen));
    // Asked by Esc, it stays as the focus comes to the button.
    press_and_see(&mut screen, esc);
    press_and_see(&mut screen, on);
    assert!(asks(&screen));
    press_and_see(&mut screen, off);
    assert!(!asks(&screen));
    press_and_see(&mut screen, on);
    assert!(asks(&screen));
    click_on(&mut screen, HitId::Input(InputTarget::Login(2)));
    assert!(!asks(&screen), "{}", screen.text());
    // Three presses before the next frame.
    press(&mut screen, on);
    press(&mut screen, enter);
    press(&mut screen, enter);
    assert!(asks(&screen) && !logs_out(&screen.sent()));
    // Another form for the same session: nobody asked anything there.
    screen.draw();
    let target = crate::matrix::ReauthTarget {
        homeserver: "https://example.org".into(),
        user_id: "@alice:example.org".into(),
        device_id: "DEV1".into(),
        kind: crate::matrix::ReauthKind::Password,
        client_id: None,
    };
    screen.app.on_matrix(MatrixEvent::NeedReauth {
        target,
        reason: "Log in again.".into(),
    });
    screen.draw();
    assert!(!asks(&screen), "{}", screen.text());
    assert!(!logs_out(&screen.sent()));
}

/// Esc asked whether to log out, and whoever turns to the form then, to log in after all, has
/// answered that: one press on "Log out" asks again. Tried is every kind of input, every key that
/// a field may know, and a click on everything on the screen. What counts is what became of the
/// form, not which way it came about.
#[test]
fn whatever_turns_to_the_form_takes_the_question_of_the_login_back() {
    #[derive(Clone, Debug)]
    enum Way {
        Input(InputEvent),
        /// The page's own field over the password, which gets no other input of the tap.
        PageField,
        /// A key, while all that is typed is selected in the page's own field.
        Selected(InputEvent),
        /// The page's clipboard was asked for before Esc, and answers after it.
        LatePaste(&'static str),
        /// A notification, of the desktop or the phone.
        Notice,
    }
    /// An input that is new is to be tried below.
    fn is_tried(input: &InputEvent) -> bool {
        match input {
            InputEvent::Key(_)
            | InputEvent::Mouse(_)
            | InputEvent::Paste(_)
            | InputEvent::Edit { .. }
            | InputEvent::Scroll { .. }
            | InputEvent::Resize(..)
            | InputEvent::FocusGained
            | InputEvent::FocusLost => true,
            InputEvent::Shell(command) => match command {
                ShellCommand::Submit
                | ShellCommand::FocusText
                | ShellCommand::Palette
                | ShellCommand::Paste
                | ShellCommand::SendComposer
                | ShellCommand::Enter
                | ShellCommand::RecordVoice
                | ShellCommand::ViewerStep(_) => true,
            },
        }
    }
    let button = HitId::Do(Action::LoginLogout);
    let form = |screen: &Screen| match &screen.app.modal {
        Some(Modal::Login(form)) => Some((
            form.password.as_str().to_owned(),
            form.password.cursor(),
            form.focus,
        )),
        _ => None,
    };
    let clock = GivenClock::start();
    // Something is typed in the field, with the caret in it, and Esc has asked.
    let asked = |platform, window, (size, bar)| {
        let mut screen = login_again_on(platform, window, 0);
        turn_to(&mut screen, size, bar);
        for letter in "abc".chars() {
            screen.key(KeyCode::Char(letter));
        }
        screen.key(KeyCode::Left);
        screen.key(KeyCode::Esc);
        clock.pass(GUARD);
        assert!(screen.app.question().is_some(), "{}", screen.text());
        screen.sent();
        screen
    };
    let codes = [
        KeyCode::Backspace,
        KeyCode::Enter,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Delete,
        KeyCode::Insert,
        KeyCode::Esc,
    ];
    let codes = codes
        .into_iter()
        .chain("abdefhkuvwyz !?".chars().map(KeyCode::Char));
    let mut inputs: Vec<InputEvent> = Vec::new();
    for code in codes {
        for mods in [
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
        ] {
            inputs.push(InputEvent::Key(KeyEvent::new(code, mods)));
        }
        let kind = KeyEventKind::Repeat;
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        inputs.push(InputEvent::Key(KeyEvent { kind, ..key }));
    }
    // (That the caret of the page's field is elsewhere is no input here: a page may say so by
    // itself, and a tap that puts it there is told apart.)
    inputs.extend(["", "abcd", "abc secret"].map(|text| InputEvent::Edit {
        text: text.to_owned(),
        cursor: text.len(),
    }));
    inputs.extend(["", "x", "two words"].map(|text| InputEvent::Paste(text.to_owned())));
    inputs.extend(
        [
            ShellCommand::Submit,
            ShellCommand::FocusText,
            ShellCommand::Palette,
            ShellCommand::Paste,
            ShellCommand::SendComposer,
            ShellCommand::Enter,
            ShellCommand::RecordVoice,
            ShellCommand::ViewerStep(true),
        ]
        .map(InputEvent::Shell),
    );
    inputs.extend([InputEvent::FocusLost, InputEvent::FocusGained]);
    assert!(inputs.iter().all(is_tried));

    let (mut turned, mut stayed, mut in_a_field) = (0, 0, 0);
    for (platform, size) in [
        (Platform::Terminal, ((80, 24), false)),
        (Platform::Browser, ((80, 24), false)),
        (Platform::Browser, ((41, 23), true)),
    ] {
        for window in LOGIN_AGAIN {
            let screen = asked(platform, window, size);
            let ((width, height), _) = size;
            let mut ways: Vec<Way> = inputs.iter().cloned().map(Way::Input).collect();
            ways.push(Way::Input(InputEvent::Resize(width, height)));
            ways.push(Way::Notice);
            if platform == Platform::Browser {
                ways.push(Way::PageField);
            }
            // (The browser's login has no field, for a paste or for something selected.)
            if platform == Platform::Browser && screen.app.text_focus().is_some() {
                in_a_field += 1;
                ways.extend(["", "x", "two words"].map(Way::LatePaste));
                let keys = inputs.iter().filter(|it| matches!(it, InputEvent::Key(_)));
                ways.extend(keys.cloned().map(Way::Selected));
            }
            // Everything there is on the screen, once.
            let mut seen: Vec<Option<HitId>> = vec![Some(button)];
            for (column, row) in (0..height).flat_map(|row| (0..width).map(move |x| (x, row))) {
                let target = screen.app.hits.at(column, row);
                if seen.contains(&target) {
                    continue;
                }
                seen.push(target);
                for kind in [
                    MouseEventKind::Down(MouseButton::Left),
                    MouseEventKind::Down(MouseButton::Right),
                    MouseEventKind::Down(MouseButton::Middle),
                    MouseEventKind::Drag(MouseButton::Left),
                    MouseEventKind::Up(MouseButton::Left),
                    MouseEventKind::Moved,
                ] {
                    ways.push(Way::Input(InputEvent::Mouse(MouseEvent {
                        kind,
                        ..click((column, row))
                    })));
                }
                let lines = 1;
                ways.push(Way::Input(InputEvent::Scroll { column, row, lines }));
            }
            assert!(seen.len() > 4, "{seen:?}\n{}", screen.text());
            for way in ways {
                let mut screen = asked(platform, window, size);
                let paste = matches!(way, Way::LatePaste(_)).then(|| {
                    screen.app.on_event(InputEvent::Shell(ShellCommand::Paste));
                    let asked_for = screen.app.take_os_requests();
                    let [OsRequest::ReadClipboard { id }] = asked_for.as_slice() else {
                        panic!("the clipboard was not asked for: {asked_for:?}");
                    };
                    screen.key(KeyCode::Esc);
                    clock.pass(GUARD);
                    assert!(screen.app.question().is_some(), "{}", screen.text());
                    *id
                });
                screen.app.take_dirty();
                let before = form(&screen);
                let clicked = match &way {
                    Way::Input(InputEvent::Mouse(mouse)) => {
                        let on = screen.app.hits.at(mouse.column, mouse.row);
                        matches!(mouse.kind, MouseEventKind::Down(_))
                            && !matches!(on, Some(HitId::KeyBar(_)))
                    }
                    Way::PageField | Way::Notice => true,
                    Way::Input(_) | Way::Selected(_) | Way::LatePaste(_) => false,
                };
                match way.clone() {
                    Way::Input(input) => screen.app.on_event(input),
                    Way::PageField => screen.app.field_tapped(),
                    Way::Selected(key) => {
                        let selected = SelectedText {
                            text: "abc",
                            start: 0,
                            end: 3,
                        };
                        screen.app.on_event_selected(key, selected);
                    }
                    Way::LatePaste(text) => {
                        let id = paste.expect("it was asked for");
                        screen.app.on_clipboard_paste(id, text.to_owned());
                    }
                    Way::Notice => screen.app.on_matrix(MatrixEvent::NoticeClicked {
                        room_id: "!cats:example.org".into(),
                        event: None,
                    }),
                }
                let is_drawn = screen.app.take_dirty();
                let goes = screen.app.question().is_none();
                screen.draw();
                let what = format!("{platform:?}, {window}, {way:?}\n{}", screen.text());
                assert!(
                    is_drawn || !goes,
                    "the question is still on the screen: {what}"
                );
                assert!(!logs_out(&screen.sent()), "{what}");
                let after = form(&screen);
                let there = matches!(after, Some((.., LoginForm::LOGOUT_BUTTON)));
                if !there && (clicked || after != before) {
                    turned += 1;
                    assert_eq!(screen.app.question(), None, "{what}");
                }
                if screen.app.question().is_some() {
                    stayed += 1;
                    continue;
                }
                // (Where a login is under way there is none.)
                let at = screen.app.hits.rect_of(button);
                let Some(at) = at.filter(|_| screen.app.login_has_logout()) else {
                    continue;
                };
                let at = (at.x + 1, at.y);
                clock.pass(GUARD);
                screen.tap(at);
                assert!(!logs_out(&screen.sent()), "{what}");
                assert!(screen.app.question().is_some(), "{what}");
                clock.pass(GUARD);
                click_on(&mut screen, button);
                assert!(logs_out(&screen.sent()), "{what}\n{}", screen.text());
            }
        }
    }
    assert!(turned > 300 && stayed > 50, "{turned}, {stayed}");
    assert_eq!(in_a_field, 2, "on both sizes of the browser");
}

/// It broke off while Esc asked: Enter in the field, or on the button of the browser's login,
/// says that, and the question is not in its way.
#[test]
fn a_login_that_cannot_be_sent_says_why_in_place_of_the_question() {
    for window in LOGIN_AGAIN {
        let mut screen = login_again(window, 0);
        screen.key(KeyCode::Esc);
        assert!(screen.app.question().is_some(), "{}", screen.text());
        screen.app.session_restarting = true;
        let why = screen.app.offline_or_demo_reason();
        screen.key(KeyCode::Enter);
        assert_eq!(screen.app.question(), None, "{window}");
        let words = words_in_window(&screen);
        assert!(words.contains(why), "{window}\n{}", screen.text());
        assert!(!words.contains("Log out here?"), "{window}\n{words}");
        assert!(screen.sent().is_empty(), "{window}");
    }
}

/// Enter in the field logs in, whatever Esc has asked: how that goes is said then, not what a
/// logout loses.
#[test]
fn a_login_that_is_under_way_ends_the_login_s_question() {
    let mut screen = login_again(LOGIN_AGAIN[0], 0);
    screen.key(KeyCode::Esc);
    assert!(screen.app.question().is_some(), "{}", screen.text());
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    let logs_in = |sent: &MatrixCmd| matches!(sent, MatrixCmd::ReauthPassword { .. });
    assert!(sent.iter().any(logs_in), "{sent:?}");
    for (news, says) in [
        (None, "Re-authenticating"),
        (Some("Wrong password"), "Wrong password"),
    ] {
        if let Some(error) = news {
            screen
                .app
                .on_matrix(MatrixEvent::LoginFailed(error.to_owned()));
            screen.draw();
        }
        let text = screen.text();
        assert_eq!(screen.app.question(), None, "{text}");
        assert!(text.contains(says), "{says}\n{text}");
        assert!(!text.contains("Log out here?"), "{text}");
    }
}

/// The stores of earlier logins are counted while it is asked: what is lost now has to be read
/// for a moment. Where nothing more is lost than it says, the next press is the answer.
#[test]
fn the_login_s_logout_that_comes_to_lose_more_has_to_be_read_again() {
    let clock = GivenClock::start();
    for (before, after, at_once) in [(0, 2, false), (1, 2, false), (2, 0, true), (2, 2, true)] {
        let mut screen = login_again(LOGIN_AGAIN[0], before);
        screen.key(KeyCode::BackTab);
        clock.pass(GUARD);
        screen.app.on_matrix(MatrixEvent::EarlierStores(after));
        screen.draw();
        let what = format!("{before} to {after}\n{}", screen.text());
        assert!(screen.app.question().is_some(), "{what}");
        screen.key(KeyCode::Enter);
        assert_eq!(logs_out(&screen.sent()), at_once, "{what}");
        if !at_once {
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            assert!(logs_out(&screen.sent()), "{what}");
        }
    }
}

/// So it is with the messages that wait, also where nobody knew whether some do, and where it
/// turns out that there are more; and with drafts.
#[test]
fn the_login_s_logout_that_comes_to_lose_messages_has_to_be_read_again() {
    let clock = GivenClock::start();
    let none = (Queued::Nothing, 0);
    for (before, after, at_once) in [
        (none, (Queued::Something(1), 0), false),
        ((Queued::Unknown, 0), (Queued::Something(1), 0), false),
        ((Queued::Something(1), 0), (Queued::Something(2), 0), false),
        ((Queued::Something(2), 0), (Queued::Something(1), 0), false),
        ((Queued::Something(1), 0), none, true),
        (none, (Queued::Nothing, 1), false),
        ((Queued::Nothing, 1), (Queued::Nothing, 2), false),
        ((Queued::Nothing, 2), (Queued::Nothing, 1), false),
        ((Queued::Something(1), 1), (Queued::Nothing, 1), false),
        ((Queued::Nothing, 2), none, true),
    ] {
        let mut screen = login_again(LOGIN_AGAIN[0], 0);
        hears(&mut screen.app, before.0, before.1);
        screen.key(KeyCode::BackTab);
        clock.pass(GUARD);
        hears(&mut screen.app, after.0, after.1);
        screen.draw();
        let what = format!("{before:?} to {after:?}\n{}", screen.text());
        let says = words_in_window(&screen).contains("not sent yet");
        assert_eq!(says, after != none, "{what}");
        screen.key(KeyCode::Enter);
        assert_eq!(logs_out(&screen.sent()), at_once, "{what}");
        if !at_once {
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            assert!(logs_out(&screen.sent()), "{what}");
        }
    }
}

/// It could not be done: that is said at once, and nothing is asked.
#[test]
fn the_login_does_not_ask_to_log_out_while_nothing_can_be_sent() {
    type Tries = fn(&mut Screen);
    let tries: [(&str, Tries); 2] = [
        ("Esc", |screen| screen.key(KeyCode::Esc)),
        ("the button", |screen| {
            click_on(screen, HitId::Do(Action::LoginLogout));
        }),
    ];
    for (what, tries) in tries {
        let mut screen = login_again(LOGIN_AGAIN[0], 0);
        screen.app.session_restarting = true;
        for _ in 0..2 {
            tries(&mut screen);
            let text = screen.text();
            assert!(!text.contains("Log out here?"), "{what}\n{text}");
            let Some(Modal::Login(form)) = &screen.app.modal else {
                panic!("the login");
            };
            assert!(form.error.is_some(), "{what}\n{text}");
            assert_eq!(screen.app.question(), None, "{what}");
        }
        // Going on to the button says nothing yet, and does not ask either.
        let on_it = |screen: &Screen| match &screen.app.modal {
            Some(Modal::Login(form)) => form.focus == LoginForm::LOGOUT_BUTTON,
            _ => panic!("the login"),
        };
        while !on_it(&screen) {
            screen.key(KeyCode::Tab);
        }
        assert_eq!(screen.app.question(), None, "{what}");
        screen.key(KeyCode::Tab);
        // It broke off while it was asked: the press says so, too.
        screen.app.session_restarting = false;
        screen.key(KeyCode::Esc);
        assert!(screen.app.question().is_some(), "{what}");
        screen.app.session_restarting = true;
        click_on(&mut screen, HitId::Do(Action::LoginLogout));
        assert_eq!(screen.app.question(), None, "{what}");
        screen.app.session_restarting = false;
        assert!(!logs_out(&screen.sent()), "{what}");
    }
}
