//! What holds for every question in the app, one after the other: it is open only where its words
//! can be read, whatever the size of the window, and it is over once the user does something
//! else.
//!
//! A window that asks something new goes into the list here ([`everything_that_asks`]).

use super::log_out::{LOSES, with_losses};
use super::login::{LOGIN_AGAIN, login_again};
use super::people::asking_about_people;
use super::soon_after::with_a_menu;
use super::{Screen, click_on, hears, press, press_and_see, title_of_window, words_in_window};
use crate::action::Action;
use crate::app::question::About;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::manage::{Click, Confirm, InfoRow, RoleChooser, SettingSubview};
use crate::matrix::{
    DevicesCmd, MatrixCmd, Queued, RoomDetails, RoomKnockRequest, SpaceChild, SpaceDetails,
};
use crate::modal::{LoginForm, Modal, Setting};
use crate::ui;
use crate::ui::hit::HitId;

/// A new size keeps the question and brings its row into view: on a phone the first tap may
/// put the keyboard away.
#[test]
fn a_question_stays_open_in_a_window_of_another_size() {
    let mut screen = Screen::open((41, 23), "extra: room info populated", |app| {
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("room info");
        };
        info.select(InfoRow::Leave);
        info.reveal = true;
    });
    let at = screen.find("Leave room").unwrap();
    screen.tap(at);
    for size in [(41, 40), (41, 12), (90, 14), (41, 23)] {
        screen.resize(size);
        let asked = Some(About::Row(Confirm::Leave));
        assert_eq!(screen.app.window_asks(), asked, "{size:?}");
        assert!(screen.find("Leave room").is_some(), "{}", screen.text());
        assert!(screen.find(&screen.asks("to leave")).is_some());
    }
    let at = screen.find("Leave room").unwrap();
    screen.sent();
    screen.app.clicks_apart();
    screen.tap(at);
    assert_eq!(screen.sent().len(), 1);
}

/// The windows where Del, or another key of a row, asks before it does something, and what
/// it is asked with there.
pub(super) fn asking_rows() -> Vec<(&'static str, Screen, KeyEvent)> {
    const SIZE: (u16, u16) = (80, 24);
    let del = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
    let ignore = KeyEvent::new(KeyCode::Char('i'), KeyModifiers::ALT);
    let row = |details: fn(&mut RoomDetails), row: InfoRow| {
        Screen::open(SIZE, "extra: room info populated", |app| {
            let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                panic!("room info");
            };
            let mut changed = info.details.clone().unwrap();
            details(&mut changed);
            info.set_details(changed);
            info.select(row);
            info.reveal = true;
        })
    };
    let as_it_is: fn(&mut RoomDetails) = |_| {};
    let asked: fn(&mut RoomDetails) = |details| {
        details.knock_requests = vec![RoomKnockRequest {
            user_id: "@dave:example.org".into(),
            name: "Dave".into(),
            reason: None,
            acceptable: true,
            declinable: true,
            bannable: true,
        }];
    };
    let space: fn(&mut RoomDetails) = |details| {
        details.space = Some(SpaceDetails {
            children: vec![SpaceChild {
                room_id: "!inside:example.org".into(),
                name: "inside".into(),
                ..SpaceChild::default()
            }],
            more: false,
            can_edit: true,
            names_error: None,
        });
    };
    let mut addresses = Screen::open(SIZE, "extra: room info addresses populated", |_| {});
    addresses.key(KeyCode::Tab);
    for _ in 0..3 {
        addresses.key(KeyCode::Down);
    }
    vec![
        ("a member", row(as_it_is, InfoRow::Member(1)), del),
        ("a banned one", row(as_it_is, InfoRow::Member(3)), del),
        ("ignored", row(as_it_is, InfoRow::Member(1)), ignore),
        ("a request", row(asked, InfoRow::KnockRequest(0)), del),
        ("a room of a space", row(space, InfoRow::Child(0)), del),
        ("an address", addresses, del),
        ("a keyword", Screen::open(SIZE, "keywords", |_| {}), del),
    ]
}

/// Two presses in one go, before the app comes to draw anything.
#[test]
fn presses_before_the_next_frame_only_ask() {
    // (The settings also ask what a logout would lose.)
    let asks = |it: &MatrixCmd| {
        matches!(
            it,
            MatrixCmd::Devices(DevicesCmd::CatchesAfterLogout { .. }) | MatrixCmd::AskQueued { .. }
        )
    };
    let done = |screen: &mut Screen| {
        let mut sent = screen.sent();
        sent.retain(|it| !asks(it));
        sent
    };
    for (what, mut screen, key) in everything_that_asks() {
        screen.sent();
        for _ in 0..3 {
            press(&mut screen, key);
        }
        let sent = done(&mut screen);
        assert!(sent.is_empty(), "{what}: {sent:?}");
        screen.draw();
        assert!(
            ui::question_words(&screen.app).is_some(),
            "{what}\n{}",
            screen.text()
        );
        press(&mut screen, key);
        let sent = done(&mut screen);
        assert_eq!(sent.len(), 1, "{what}: {sent:?}");
        assert_eq!(ui::question_words(&screen.app), None, "{what}");
    }
}

/// While a window asks, Enter counts for more than elsewhere in it: one that may still be down
/// from before is no answer.
#[test]
fn enter_settles_something_while_a_window_asks() {
    for (what, mut screen, key) in everything_that_asks() {
        assert!(!screen.app.enter_settles(), "{what}");
        press_and_see(&mut screen, key);
        assert!(screen.app.enter_settles(), "{what}");
    }
}

/// Whatever asks by a row, a button or an entry: highlighted in its window, with the key that
/// asks and answers.
pub(super) fn everything_that_asks() -> Vec<(&'static str, Screen, KeyEvent)> {
    const SIZE: (u16, u16) = (80, 24);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    // The rows of a request with its reason and its buttons fill a low window.
    let (_, mut request, del) = asking_rows()
        .into_iter()
        .find(|(what, ..)| *what == "a request")
        .unwrap();
    let Some(Modal::RoomInfo(info)) = &mut request.app.modal else {
        panic!("room info");
    };
    let mut details = info.details.clone().unwrap();
    details.knock_requests[0].reason = Some("I would like to come in, please. ".repeat(6));
    info.set_details(details);
    request.draw();
    let mut menu = with_a_menu(SIZE);
    let Some(Modal::Menu(entries)) = &mut menu.app.modal else {
        panic!("a menu");
    };
    let asks = |item: &crate::menu::Item| item.confirm.is_some();
    entries.select(entries.items.iter().position(asks).unwrap());
    menu.draw();
    let mut all = asking_about_people();
    let keyword = |it: &(&str, Screen, KeyEvent)| it.0 == "a keyword";
    all.extend(asking_rows().into_iter().filter(keyword));
    all.push(("a request with its reason", request, del));
    all.push(("an entry of a menu", menu, enter));
    let log_out = |loses| with_losses(SIZE, false, Setting::Logout, loses);
    all.push(("log out, with one loss", log_out(LOSES[0]), enter));
    all.push(("log out, with all losses", log_out(LOSES[4]), enter));
    let again = |window, stores| {
        let mut screen = login_again(window, stores);
        let Some(Modal::Login(form)) = &mut screen.app.modal else {
            panic!("the login");
        };
        form.focus = LoginForm::LOGOUT_BUTTON;
        screen.draw();
        screen
    };
    all.push(("log out at the login", again(LOGIN_AGAIN[0], 0), enter));
    all.push(("log out, old stores too", again(LOGIN_AGAIN[1], 2), enter));
    let mut unsent = again(LOGIN_AGAIN[0], 2);
    hears(&mut unsent.app, Queued::Something(1), 1);
    unsent.draw();
    all.push(("log out, unsent messages too", unsent, enter));
    all
}

/// The words in the open menu: it has no last line to go back by.
fn words_where_it_asks(screen: &Screen) -> String {
    if !matches!(screen.app.modal, Some(Modal::Menu(_))) {
        return words_in_window(screen);
    }
    let rows = screen.text();
    let words: Vec<&str> = rows.split_whitespace().collect();
    words.join(" ")
}

/// In a window of any size it is asked with all of its words, or not at all: whether it was
/// asked there, or in a larger one. Whoever is to choose the same role again sees it.
#[test]
fn a_question_is_open_only_where_it_can_be_read() {
    let mut asked = std::collections::BTreeMap::new();
    let mut named = std::collections::BTreeSet::new();
    let mut look = |what: &'static str, screen: &Screen, size: (u16, u16)| {
        let text = format!("{what}, {size:?}\n{}", screen.text());
        let words = words_where_it_asks(screen);
        let (yes, no) = asked.entry(what).or_insert((0, 0));
        let Some(question) = ui::question_words(&screen.app) else {
            *no += 1;
            for of_one in [
                "again to",
                "Again to",
                "again logs out",
                "again removes",
                "Log out here?",
            ] {
                assert!(!words.contains(of_one), "{text}");
            }
            return;
        };
        *yes += 1;
        assert!(words.contains(&question), "{question}: {text}");
        // Nobody gets a role for good, is removed or not let in without being named.
        if let Some(
            About::Raise { user_id, .. }
            | About::Row(Confirm::Remove(user_id) | Confirm::DeclineKnock(user_id)),
        ) = screen.app.question()
        {
            let name = match user_id.starts_with("@dave:") {
                true => "Dave",
                false => "Bob",
            };
            let title = title_of_window(screen);
            assert!(title.contains(name), "{title}: {text}");
            named.insert(what);
        }
        let chooser = match &screen.app.modal {
            Some(Modal::RoomInfo(info)) => info.on_top.roles(),
            Some(Modal::UserInfo(popup)) => popup.on_top.roles(),
            _ => None,
        };
        if let Some((level, role)) = chooser.and_then(RoleChooser::chosen) {
            let role = format!("{role} ({level})");
            assert!(words.contains(&role), "{role}: {text}");
        }
    };
    for size in [18, 22, 26, 30, 36, 41, 60, 80]
        .into_iter()
        .flat_map(|width| (5..=16).map(move |height| (width, height)))
    {
        for (what, mut screen, key) in everything_that_asks() {
            screen.resize(size);
            press_and_see(&mut screen, key);
            look(what, &screen, size);
            screen.resize((80, 24));
            if ui::question_words(&screen.app).is_none() {
                press_and_see(&mut screen, key);
            }
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            screen.resize(size);
            look(what, &screen, size);
        }
    }
    let both = |(yes, no): &(i32, i32)| *yes > 0 && *no > 0;
    assert!(asked.values().all(both), "{asked:?}");
    assert!(named.contains("an admin to be"), "{named:?}");
    assert!(named.contains("an admin to be in user info"), "{named:?}");
    assert!(named.contains("a request with its reason"), "{named:?}");
}

/// Typing narrows the list, or goes on with an address or a keyword: that is something else than
/// an answer, also when the same is there again. (For "New chat" and the login:
/// `whatever_else_is_done_takes_the_question_back` in [`crate::app::begun`], and
/// `whatever_turns_to_the_form_takes_the_question_of_the_login_back` in `login.rs`.)
#[test]
fn typing_takes_a_question_beside_a_field_back() {
    let letter = InputEvent::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    // The page's own field.
    let edit = InputEvent::Edit {
        text: "b".into(),
        cursor: 1,
    };
    let mut fields = std::collections::BTreeSet::new();
    for typed in [letter, InputEvent::Paste("b".into()), edit] {
        let keyword = asking_rows().into_iter();
        let keyword = keyword.filter(|(what, ..)| *what == "a keyword");
        for (what, mut screen, key) in asking_about_people().into_iter().chain(keyword) {
            // (There is no field in user info and in a list of roles.)
            if what.contains("user info") || what.contains("admin") {
                continue;
            }
            // (The page has a field of its own where the app draws one; a list that is scrolled
            // to a request has its filter out of sight.)
            let shown = ["a member", "an address", "a keyword"].contains(&what);
            if matches!(typed, InputEvent::Edit { .. }) && !shown {
                continue;
            }
            fields.insert(what);
            if what == "an address" {
                // Del in the field for an address is for what is typed: the button asks there.
                for _ in 0..8 {
                    let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
                        panic!("room info");
                    };
                    let view = info.on_top.page();
                    if matches!(view, Some(SettingSubview::Addresses { focus: 0, .. })) {
                        break;
                    }
                    screen.key(KeyCode::Tab);
                }
                let delete = Action::Manage(Click::AddressDeleteLocal(3));
                click_on(&mut screen, HitId::Do(delete));
            } else {
                press(&mut screen, key);
            }
            screen.draw();
            assert!(
                ui::question_words(&screen.app).is_some(),
                "{what}\n{}",
                screen.text()
            );
            screen.app.on_event(typed.clone());
            assert_eq!(ui::question_words(&screen.app), None, "{what}: {typed:?}");
            screen.key(KeyCode::Backspace);
            assert_eq!(ui::question_words(&screen.app), None, "{what}: {typed:?}");
        }
    }
    for what in ["a member", "an address", "a keyword"] {
        assert!(fields.contains(what), "{what}");
    }
}
