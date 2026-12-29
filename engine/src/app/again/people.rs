//! What asks at somebody's row or in their window: removing, banning or ignoring them, their
//! role, what they are trusted with. The question belongs to that one person and goes as soon as
//! the list, the row or the person is another.

use super::chats::{no_chat_yet, there_is_no_chat};
use super::everywhere::asking_rows;
use super::{SIZES, Screen, click, click_on, press, press_and_see, words_in_window};
use crate::action::Action;
use crate::app::App;
use crate::app::question::NO_ROOM;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::manage::{Click, InfoRow, OnTop, RoleChooser, SettingSubview, SpaceRef};
use crate::matrix::{
    ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, Membership, RoomCategory, RoomMember,
    RoomSummary, UserProfile,
};
use crate::modal::Modal;
use crate::people::{UserAction, UserInfoRow};
use crate::person::{Own, Person};
use crate::ui;
use crate::ui::hit::{HitId, InputTarget};

#[test]
fn a_second_tap_on_a_members_button_does_what_it_says() {
    type Sent = fn(&[MatrixCmd]) -> bool;
    let cases: [(usize, Click, Sent); 3] = [
        (1, Click::MemberIgnore, |sent| {
            matches!(sent, [MatrixCmd::IgnoreUser { .. }])
        }),
        (1, Click::MemberRemove, |sent| {
            matches!(sent, [MatrixCmd::Manage(ManageCmd::Kick { .. })])
        }),
        (3, Click::MemberUnban, |sent| {
            matches!(sent, [MatrixCmd::Manage(ManageCmd::Unban { .. })])
        }),
    ];
    for size in SIZES {
        for (member, click, right) in cases {
            let mut screen = Screen::open(size, "extra: room info populated", |app| {
                let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                    panic!("room info");
                };
                info.select(InfoRow::Member(member));
                info.reveal = true;
            });
            // On a phone the row has no room for its buttons: it opens the user info.
            let button = HitId::Do(Action::Manage(click));
            let Some(button) = screen.app.hits.rect_of(button) else {
                assert!(size.0 < 60, "{click:?} at {size:?}:\n{}", screen.text());
                continue;
            };
            let sent = screen.tap_twice_at((button.x + 1, button.y), "Esc to", |_| ());
            assert!(
                right(&sent),
                "{click:?} at {size:?}: {sent:?}\n{}",
                screen.text()
            );
        }
    }
}

#[test]
fn a_second_tap_on_ignore_user_ignores_them_also_with_a_ban_begun() {
    for size in SIZES {
        let mut seen = 0;
        for window in ["user info idle", "user info ban prompt"] {
            let mut screen = Screen::open(size, window, |_| ());
            // (Under the ban question the row may be out of sight: looked for with the wheel.)
            for _ in 0..12 {
                if screen.find("Ignore user").is_some() {
                    break;
                }
                screen.app.on_event(InputEvent::Scroll {
                    column: size.0 / 2,
                    row: size.1 / 3,
                    lines: 1,
                });
                screen.draw();
            }
            let sent = screen.tap_twice("Ignore user", "again", |_| ());
            let Some(sent) = sent else { continue };
            seen += 1;
            assert!(
                matches!(sent.as_slice(), [MatrixCmd::IgnoreUser { .. }]),
                "{window} at {size:?}: {sent:?}\n{}",
                screen.text()
            );
        }
        assert!(seen > 0, "{size:?}");
    }
}

/// The last admin is asked before they give it up. The question takes the heading's row, so
/// that the options stay where they are.
#[test]
fn a_second_tap_on_the_same_role_gives_up_the_last_admins() {
    for size in SIZES {
        let mut screen = Screen::open(size, "extra: room info populated", |app| {
            let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                panic!("room info");
            };
            info.select(InfoRow::Member(0));
            let me = &mut info.details.as_mut().unwrap().members[0];
            me.role_editable = true;
            let me = me.clone();
            info.on_top = OnTop::Roles(RoleChooser::new(
                &Person::from_member(&me, true),
                Own {
                    creator: true,
                    level: 100,
                    admins: 1,
                },
            ));
        });
        for _ in 0..2 {
            screen.key(KeyCode::Down);
        }
        let last_admin = match screen.app.key_bar {
            true => "Last admin! Tap again",
            false => "Last admin! Press Enter again",
        };
        let sent = screen.tap_twice("Default (0)", last_admin, |_| ());
        let sent = sent.unwrap_or_else(|| panic!("{size:?}\n{}", screen.text()));
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::Manage(ManageCmd::SetRole { .. })]
            ),
            "{size:?}: {sent:?}\n{}",
            screen.text()
        );
    }
}

/// All that asks first in Room info and in user info, highlighted there, with the key that asks
/// and answers.
pub(super) fn asking_about_people() -> Vec<(&'static str, Screen, KeyEvent)> {
    const SIZE: (u16, u16) = (80, 24);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let me = || RoomMember {
        user_id: "@alice:example.org".into(),
        name: "Alice".into(),
        power_level: 100,
        own: true,
        role_editable: true,
        ..RoomMember::default()
    };
    let gives_it_up = || {
        let mut chooser = RoleChooser::new(
            &Person::from_member(&me(), true),
            Own {
                creator: true,
                level: 100,
                admins: 1,
            },
        );
        assert!(chooser.select(1));
        Some(chooser)
    };
    let bob = || RoomMember {
        user_id: "@bob:example.org".into(),
        name: "Bob".into(),
        role_editable: true,
        ..RoomMember::default()
    };
    let raises_him = || {
        let own = Own {
            creator: false,
            level: 100,
            admins: 1,
        };
        let mut chooser = RoleChooser::new(&Person::from_member(&bob(), true), own);
        assert!(chooser.select(0));
        Some(chooser)
    };
    let room_info = |row: InfoRow, chooser: Option<RoleChooser>| {
        Screen::open(SIZE, "extra: room info populated", |app| {
            let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                panic!("room info");
            };
            info.select(row);
            if let Some(chooser) = &chooser {
                let details = info.details.as_mut().unwrap();
                details.members[0] = me();
                details.members[1] = bob();
                details.own_is_creator = chooser.own.creator;
                details.own_power_level = chooser.own.level;
            }
            info.on_top = chooser.map_or(OnTop::Nothing, OnTop::Roles);
            info.reveal = true;
        })
    };
    let user_info = |action: UserAction, chooser: Option<RoleChooser>| {
        Screen::open(SIZE, "user info idle", |app| {
            // (Our own window, for what we would give up.)
            let member = chooser
                .as_ref()
                .map(|it| if it.is_self { me() } else { bob() });
            let whom = match &chooser {
                Some(chooser) => chooser.user_id.as_str(),
                None => "@bob:example.org",
            };
            let ctx = app.user_info_ctx(whom);
            let Some(Modal::UserInfo(popup)) = &mut app.modal else {
                panic!("user info");
            };
            popup.user_id = whom.to_owned();
            popup.initial_member = member;
            if let Some(chooser) = &chooser {
                popup.own_is_creator = chooser.own.creator;
                popup.own_power_level = chooser.own.level;
            }
            let is_it = |row: &UserInfoRow| *row == UserInfoRow::Action(action);
            let at = popup.rows(&ctx).iter().position(is_it);
            popup.select(at.unwrap(), &ctx);
            popup.on_top = chooser.map_or(OnTop::Nothing, OnTop::Roles);
            popup.reveal = true;
        })
    };
    let out_of_its_space = Screen::open(SIZE, "extra: room info populated", |app| {
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("room info");
        };
        info.set_space_context(
            Some(SpaceRef {
                id: "!work:example.org".into(),
                name: "Work".into(),
                can_edit: true,
            }),
            false,
        );
        info.select(InfoRow::RemoveFromSpace);
        info.reveal = true;
    });
    let mut not_ignored_any_more = user_info(UserAction::IgnoreToggle, None);
    let bob = "@bob:example.org".to_owned();
    let is_ignored = MatrixEvent::IgnoredUsers(vec![bob]);
    not_ignored_any_more.app.on_matrix(is_ignored);
    not_ignored_any_more.draw();
    let mut all = asking_rows();
    all.retain(|(what, ..)| *what != "a keyword");
    all.extend([
        ("a room out of its space", out_of_its_space, enter),
        (
            "not ignored any more, in user info",
            not_ignored_any_more,
            enter,
        ),
        ("leaving", room_info(InfoRow::Leave, None), enter),
        (
            "the last admin",
            room_info(InfoRow::Member(0), gives_it_up()),
            enter,
        ),
        (
            "ignored in user info",
            user_info(UserAction::IgnoreToggle, None),
            enter,
        ),
        (
            "the last admin in user info",
            user_info(UserAction::Role, gives_it_up()),
            enter,
        ),
        (
            "an admin to be",
            room_info(InfoRow::Member(1), raises_him()),
            enter,
        ),
        (
            "an admin to be in user info",
            user_info(UserAction::Role, raises_him()),
            enter,
        ),
    ]);
    all
}

/// Neither is anything done there, nor is it kept from the user why.
#[test]
fn a_question_about_people_without_room_for_its_words_is_over() {
    for (what, mut screen, key) in asking_about_people() {
        let small = (18, 6);
        screen.resize(small);
        for _ in 0..2 {
            screen.sent();
            screen.app.toast = None;
            press(&mut screen, key);
            screen.draw();
            assert_eq!(
                ui::question_words(&screen.app),
                None,
                "{what}\n{}",
                screen.text()
            );
            let told = screen.app.toast.as_ref().map(|(words, _)| words.as_str());
            assert_eq!(told, Some(NO_ROOM), "{what}\n{}", screen.text());
            let sent = screen.sent();
            assert!(sent.is_empty(), "{what}: {sent:?}");
        }
        // It was open when the room for it went: over, too.
        screen.resize((80, 24));
        press(&mut screen, key);
        screen.draw();
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
        screen.resize(small);
        screen.resize((80, 24));
        assert_eq!(ui::question_words(&screen.app), None, "{what}");
        press(&mut screen, key);
        let sent = screen.sent();
        assert!(sent.is_empty(), "{what}: {sent:?}");
    }
}

/// There and back, with no frame in between: the next press asks.
#[test]
fn a_question_about_people_is_over_once_something_else_is_highlighted() {
    let code = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for (there, back) in [
        (KeyCode::Up, KeyCode::Down),
        (KeyCode::PageDown, KeyCode::PageUp),
    ] {
        for (what, mut screen, key) in asking_about_people() {
            press(&mut screen, key);
            screen.draw();
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            screen.sent();
            press(&mut screen, code(there));
            assert_eq!(
                ui::question_words(&screen.app),
                None,
                "{what}: {there:?}\n{}",
                screen.text()
            );
            press(&mut screen, code(back));
            screen.draw();
            assert_eq!(ui::question_words(&screen.app), None, "{what}: {there:?}");
        }
    }
}

/// A list key at the end of a list goes nowhere; somebody looks around, and answers nothing.
#[test]
fn a_list_key_takes_a_question_about_people_back_also_where_the_list_ends() {
    let mut seen = 0;
    for code in [KeyCode::End, KeyCode::PageDown] {
        for (what, mut screen, key) in asking_about_people() {
            let end = KeyEvent::new(KeyCode::End, KeyModifiers::NONE);
            // (The last of these lists that asks.)
            press(&mut screen, end);
            screen.draw();
            screen.sent();
            press(&mut screen, key);
            screen.draw();
            if ui::question_words(&screen.app).is_none() {
                continue;
            }
            seen += 1;
            press(&mut screen, KeyEvent::new(code, KeyModifiers::NONE));
            assert_eq!(ui::question_words(&screen.app), None, "{what}: {code:?}");
            screen.draw();
            press(&mut screen, key);
            let sent = screen.sent();
            assert!(sent.is_empty(), "{what}: {code:?}: {sent:?}");
        }
    }
    assert_eq!(seen, 20);
}

/// There is one question: what else is pressed at the same row asks its own, or opens a page.
#[test]
fn a_question_about_somebody_gives_way_to_what_else_is_pressed_there() {
    let alt = |letter| KeyEvent::new(KeyCode::Char(letter), KeyModifiers::ALT);
    let of = |name: &str| {
        let all = asking_about_people().into_iter();
        let (_, screen, key) = all.into_iter().find(|(what, ..)| *what == name).unwrap();
        (screen, key)
    };
    for with in ['i', 'b', 'r'] {
        let (mut screen, key) = of("a member");
        let ask = |screen: &mut Screen, key: KeyEvent| {
            press(screen, key);
            screen.draw();
            ui::question_words(&screen.app)
        };
        let to_remove = ask(&mut screen, key);
        assert!(to_remove.is_some());
        let other = ask(&mut screen, alt(with));
        assert_ne!(other, to_remove, "{with}");
        assert_eq!(other.is_some(), with == 'i', "{with}");
        // It is not there again when the other is taken back.
        screen.key(KeyCode::Esc);
        assert_eq!(ui::question_words(&screen.app), None, "{with}");
        assert_eq!(ask(&mut screen, key), to_remove, "{with}");
        let sent = screen.sent();
        assert!(sent.is_empty(), "{with}: {sent:?}");
    }
}

/// A ban or another role was begun at a member's row, and something is pressed there that asks
/// first: the form or the list closes.
#[test]
fn a_question_about_a_member_closes_what_was_begun_at_their_row() {
    let begun = |screen: &Screen| match &screen.app.modal {
        Some(Modal::RoomInfo(info)) => {
            info.on_top.reason().is_some() || info.on_top.roles().is_some()
        }
        _ => panic!("room info"),
    };
    let button = |click| HitId::Do(Action::Manage(click));
    for begin in [Click::MemberBan, Click::MemberRole] {
        for then in [Click::MemberIgnore, Click::MemberRemove, Click::MemberChat] {
            let mut screen = Screen::open((120, 40), "extra: room info member selected", |_| ());
            click_on(&mut screen, button(begin));
            assert!(begun(&screen), "{begin:?}\n{}", screen.text());
            click_on(&mut screen, button(then));
            if then == Click::MemberChat {
                there_is_no_chat(&mut screen);
            }
            let what = format!("{begin:?}, {then:?}\n{}", screen.text());
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            assert!(!begun(&screen), "{what}");
        }
    }
}

/// Something else is pressed at the row or the address that asks, and the window stays: it is
/// no answer, and the question is over.
#[test]
fn a_question_about_people_goes_when_something_else_is_pressed_there() {
    let slot = |slot| HitId::Do(Action::Manage(Click::SettingSlot(slot)));
    let row = |at| HitId::Do(Action::Manage(Click::AddressRow(at)));
    type Press = Box<dyn Fn(&mut Screen)>;
    let click = |target: HitId| -> Press { Box::new(move |screen| click_on(screen, target)) };
    let press = |code, mods| -> Press {
        let key = InputEvent::Key(KeyEvent::new(code, mods));
        Box::new(move |screen| screen.app.on_event(key.clone()))
    };
    let not_to_ban = |screen: &mut Screen| {
        let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
            panic!("room info");
        };
        info.details.as_mut().unwrap().members[1].bannable = false;
    };
    let ways: [(&str, &str, Press); 5] = [
        ("an address", "the address itself", click(row(3))),
        ("an address", "to add one, with none typed", click(slot(1))),
        (
            "a member",
            "the filter",
            click(HitId::InputLabel(InputTarget::InfoFilter)),
        ),
        (
            "a member",
            "to ban who may not be banned",
            press(KeyCode::Char('b'), KeyModifiers::ALT),
        ),
        (
            "a room of a space",
            "to suggest it",
            press(KeyCode::Char(' '), KeyModifiers::NONE),
        ),
    ];
    for (what, other, way) in ways {
        let asking = asking_about_people().into_iter();
        let (_, mut screen, key) = asking.into_iter().find(|it| it.0 == what).unwrap();
        if what == "a member" {
            not_to_ban(&mut screen);
        }
        if what == "an address" {
            let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
                panic!("room info");
            };
            if let Some(SettingSubview::Addresses { input, .. }) = info.on_top.page_mut() {
                input.clear();
            }
        }
        press_and_see(&mut screen, key);
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
        // (Also where nothing can be sent: else the window waits for the answer.)
        screen.app.session_restarting = true;
        let window = screen.app.window_open();
        way(&mut screen);
        assert!(screen.app.window_open() == window, "{what}, {other}");
        let left = ui::question_words(&screen.app);
        assert_eq!(left, None, "{what}, {other}\n{}", screen.text());
    }
}

/// What a row does on Enter opens another window, or is under way at once.
#[test]
fn enter_at_a_row_that_del_asks_about_leaves_no_question() {
    for (what, mut screen, key) in asking_about_people() {
        if !["a member", "a banned one", "a request", "a room of a space"].contains(&what) {
            continue;
        }
        press_and_see(&mut screen, key);
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
        press(
            &mut screen,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert!(screen.app.question().is_none(), "{what}\n{}", screen.text());
        screen.draw();
        screen.key(KeyCode::Esc);
        assert!(screen.app.question().is_none(), "{what}\n{}", screen.text());
    }
}

/// A question stays at its row. One that is asked at another row while it is open leaves that
/// row where it is, under the finger: for the clicks, and for keys that come in one go.
#[test]
fn a_question_at_another_row_leaves_that_row_where_it_is() {
    let bob = |app: &mut App| {
        let Some(Modal::UserInfo(popup)) = &mut app.modal else {
            panic!("user info");
        };
        popup.initial_member = Some(RoomMember {
            user_id: "@bob:example.org".into(),
            name: "Bob".into(),
            removable: true,
            ..RoomMember::default()
        });
    };
    let mut seen = 0;
    for size in SIZES {
        for other in ["Remove from room", "Direct chat"] {
            let mut screen = Screen::open(size, "user info idle", bob);
            let Some(at) = screen.find("Ignore user") else {
                continue;
            };
            screen.tap(at);
            assert!(ui::question_words(&screen.app).is_some(), "{size:?}");
            let Some(at) = screen.find(other) else {
                continue;
            };
            seen += 1;
            screen.sent();
            screen.app.clicks_apart();
            // (Before the next frame, if the server is that fast.)
            screen.app.on_event(InputEvent::Mouse(click(at)));
            match other {
                "Direct chat" => there_is_no_chat(&mut screen),
                _ => screen.draw(),
            }
            let what = format!("{size:?}, {other}\n{}", screen.text());
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            assert_eq!(screen.find(other), Some(at), "{what}");
        }
    }
    assert!(seen >= 12, "{seen}");

    let del = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
    let mut screen = Screen::open((80, 24), "extra: room info member selected", |_| ());
    press_and_see(&mut screen, del);
    let at = screen.find("Carol").unwrap();
    press(
        &mut screen,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    );
    press_and_see(&mut screen, del);
    assert!(ui::question_words(&screen.app).is_some());
    // (The question names her, too.)
    let row = screen.find("› Carol").unwrap().1;
    assert_eq!(row, at.1, "{}", screen.text());
}

/// What the server says while something is asked may take a line above the row that asks: the
/// row stays where it was pressed.
#[test]
fn the_row_that_asks_stays_where_it_is_when_a_line_comes_above_it() {
    let bob = || RoomMember {
        user_id: "@bob:example.org".into(),
        name: "Bob".into(),
        ..RoomMember::default()
    };
    // (In a window that shows not all of it, so that there is something to scroll.)
    for (window, row, key) in [
        ("user info idle", "Ignore user", KeyCode::Enter),
        // (The question names him, too.)
        ("extra: room info member selected", "› Bob", KeyCode::Delete),
    ] {
        let mut screen = Screen::open((60, 14), window, |app| {
            let ctx = app.user_info_ctx("@bob:example.org");
            if let Some(Modal::UserInfo(popup)) = &mut app.modal {
                let ignore = UserInfoRow::Action(UserAction::IgnoreToggle);
                let at = popup.rows(&ctx).iter().position(|row| *row == ignore);
                popup.select(at.unwrap(), &ctx);
            }
        });
        if matches!(screen.app.modal, Some(Modal::RoomInfo(_))) {
            // (Not on the last row, where the list ends either way.)
            for code in [KeyCode::Down, KeyCode::Down, KeyCode::Up, KeyCode::Up] {
                screen.key(code);
            }
        }
        screen.key(key);
        assert!(ui::question_words(&screen.app).is_some(), "{window}");
        let at = screen.find(row).unwrap();
        match &mut screen.app.modal {
            // ("In room")
            Some(Modal::UserInfo(popup)) => popup.initial_member = Some(bob()),
            Some(Modal::RoomInfo(info)) => {
                let mut details = info.details.clone().unwrap();
                details.members.insert(0, bob());
                details.members[0].user_id = "@aaron:example.org".into();
                details.members[0].name = "Aaron".into();
                info.set_details(details);
            }
            _ => panic!("{window}"),
        }
        for _ in 0..2 {
            screen.draw();
            let what = format!("{window}\n{}", screen.text());
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            assert_eq!(screen.find(row), Some(at), "{what}");
        }
    }
}

/// What the server says of the person takes away what is asked: they are ignored now, or not
/// any more, or a direct chat has come, which may be the one with them.
#[test]
fn news_of_somebody_end_what_is_asked_about_them() {
    let ignored =
        |ids: &[&str]| MatrixEvent::IgnoredUsers(ids.iter().map(|id| (*id).to_owned()).collect());
    let bob: &[&str] = &["@bob:example.org"];
    let eve: &[&str] = &["@eve:example.org"];
    for (what, was, is) in [
        ("ignored", eve, bob),
        ("ignored in user info", eve, bob),
        ("ignored", bob, eve),
        ("ignored in user info", bob, eve),
    ] {
        let asking = asking_about_people().into_iter();
        let (_, mut screen, key) = asking.into_iter().find(|it| it.0 == what).unwrap();
        screen.app.on_matrix(ignored(was));
        screen.draw();
        press_and_see(&mut screen, key);
        let asked = ui::question_words(&screen.app);
        assert!(asked.is_some(), "{what}");
        // The same list once more is no news.
        screen.app.on_matrix(ignored(was));
        screen.draw();
        assert_eq!(ui::question_words(&screen.app), asked, "{what}");
        screen.app.on_matrix(ignored(is));
        screen.draw();
        assert_eq!(ui::question_words(&screen.app), None, "{what}");
        screen.sent();
        press_and_see(&mut screen, key);
        let sent = screen.sent();
        assert!(sent.is_empty(), "{what}: {sent:?}");
        assert!(ui::question_words(&screen.app).is_some(), "{what}");
    }
    for (window, mut screen, ask, _) in no_chat_yet() {
        let room = |id: &str, direct| RoomSummary {
            id: id.into(),
            name: id.into(),
            category: RoomCategory::Person,
            direct,
            encrypted: true,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            muted: false,
            call_participants: 0,
            lineage: Default::default(),
        };
        let listed = |rooms: &[(&str, bool)]| {
            let rooms = rooms.iter().map(|(id, direct)| room(id, *direct));
            MatrixEvent::Rooms(rooms.collect())
        };
        let info = match &screen.app.modal {
            Some(Modal::RoomInfo(info)) => info.room_id.clone(),
            _ => "!cats:example.org".to_owned(),
        };
        let info = info.as_str();
        let known = [(info, false), ("!carol:example.org", true)];
        screen.app.on_matrix(listed(&known));
        for (rooms, stays) in [
            // One that was there, and one that is not a direct chat.
            (vec![known[0], known[1]], true),
            (vec![known[0], known[1], ("!new:example.org", false)], true),
            (vec![known[0], known[1], ("!new:example.org", true)], false),
        ] {
            screen.draw();
            if ui::question_words(&screen.app).is_none() {
                screen.sent();
                ask(&mut screen);
                there_is_no_chat(&mut screen);
            }
            assert!(ui::question_words(&screen.app).is_some(), "{window}");
            screen.app.on_matrix(listed(&rooms));
            screen.draw();
            let asks = ui::question_words(&screen.app).is_some();
            assert_eq!(asks, stays, "{window}: {}", screen.text());
        }
    }
}

/// Somebody else has become an admin meanwhile: whoever gives it up is not the last one.
#[test]
fn the_last_admin_is_not_asked_any_more_once_there_is_another_one() {
    for what in ["the last admin", "the last admin in user info"] {
        for admins in [1, 2] {
            let asking = asking_about_people().into_iter();
            let (_, mut screen, key) = asking.into_iter().find(|it| it.0 == what).unwrap();
            press_and_see(&mut screen, key);
            assert!(ui::question_words(&screen.app).is_some(), "{what}");
            let news = match &mut screen.app.modal {
                Some(Modal::RoomInfo(info)) => {
                    let mut details = info.details.clone().unwrap();
                    details.admin_count = admins;
                    for member in &mut details.members {
                        member.role_editable = true;
                    }
                    MatrixEvent::Manage(ManageEvent::Info {
                        room_id: info.room_id.clone(),
                        result: Ok(Box::new(details)),
                    })
                }
                Some(Modal::UserInfo(popup)) => {
                    popup.request = 7;
                    let member = popup.initial_member.clone().unwrap();
                    MatrixEvent::UserProfile {
                        request: 7,
                        result: Ok(Box::new(UserProfile {
                            user_id: popup.user_id.clone(),
                            room_member: Membership::Member(member),
                            own_power_level: 100,
                            admin_count: admins,
                            ..UserProfile::default()
                        })),
                    }
                }
                _ => panic!("{what}"),
            };
            screen.app.on_matrix(news);
            screen.draw();
            let asks = ui::question_words(&screen.app).is_some();
            assert_eq!(asks, admins == 1, "{what}: {admins}\n{}", screen.text());
        }
    }
}

/// Something is under way in the window: the role that is chosen is not taken until it is done.
#[test]
fn a_role_is_not_chosen_while_something_is_under_way() {
    for what in ["the last admin", "the last admin in user info"] {
        for admins in [1, 2] {
            let asking = asking_about_people().into_iter();
            let (_, mut screen, key) = asking.into_iter().find(|it| it.0 == what).unwrap();
            let has = |screen: &mut Screen, busy| match &mut screen.app.modal {
                Some(Modal::RoomInfo(info)) => {
                    info.busy = busy;
                    info.on_top.roles_mut().unwrap().own.admins = admins;
                }
                Some(Modal::UserInfo(popup)) => {
                    popup.busy = busy;
                    popup.on_top.roles_mut().unwrap().own.admins = admins;
                }
                _ => panic!("{what}"),
            };
            has(&mut screen, Some("Saving…"));
            screen.draw();
            screen.sent();
            let option = |index| match what {
                "the last admin" => HitId::Do(Action::Manage(Click::RoleOption(index))),
                _ => HitId::UserInfoRoleOption(index),
            };
            let chosen = |screen: &Screen| match &screen.app.modal {
                Some(Modal::RoomInfo(info)) => info.on_top.roles().map(|it| it.selected),
                Some(Modal::UserInfo(popup)) => popup.on_top.roles().map(|it| it.selected),
                _ => panic!("{what}"),
            };
            let before = chosen(&screen);
            assert!(before.is_some(), "{what}");
            // Nor does the highlight move meanwhile.
            for arrow in [KeyCode::Down, KeyCode::Up] {
                press_and_see(&mut screen, KeyEvent::new(arrow, KeyModifiers::NONE));
                assert_eq!(chosen(&screen), before, "{what}: {arrow:?}");
            }
            // (The first one is the role they have.)
            for clicked in [None, None, Some(1), Some(1), Some(2), Some(0)] {
                match clicked {
                    Some(index) => click_on(&mut screen, option(index)),
                    None => press_and_see(&mut screen, key),
                }
                let sent = screen.sent();
                assert!(sent.is_empty(), "{what}: {sent:?}");
                assert_eq!(ui::question_words(&screen.app), None, "{what}");
                assert_eq!(chosen(&screen), before, "{what}: {clicked:?}");
            }
            has(&mut screen, None);
            screen.draw();
            press_and_see(&mut screen, key);
            let asks = ui::question_words(&screen.app).is_some();
            assert_eq!(asks, admins == 1, "{what}");
            assert_eq!(screen.sent().is_empty(), asks, "{what}");
        }
    }
}

/// "c" copies who it is about: that is no answer, and what it says can be read.
#[test]
fn copying_an_id_takes_the_question_back() {
    let asking = asking_about_people().into_iter();
    let (_, mut screen, enter) = asking
        .into_iter()
        .find(|it| it.0 == "ignored in user info")
        .unwrap();
    press_and_see(&mut screen, enter);
    assert!(ui::question_words(&screen.app).is_some());
    screen.key(KeyCode::Char('c'));
    assert_eq!(ui::question_words(&screen.app), None);
    let words = words_in_window(&screen);
    assert!(words.contains("Copied Matrix ID"), "{words}");
    screen.sent();
    press_and_see(&mut screen, enter);
    let sent = screen.sent();
    assert!(sent.is_empty(), "{sent:?}");
}

/// It is about somebody, not about a line of the list. News from the server that leave them
/// there leave the question, too; it goes with them, and with the right to do it.
#[test]
fn a_question_about_somebody_stays_with_them_when_the_list_changes() {
    type News = fn(&mut Vec<RoomMember>);
    let news: [(&str, bool, News); 4] = [
        ("somebody came before them", true, |members| {
            let new = RoomMember {
                user_id: "@bea:example.org".into(),
                name: "Bea".into(),
                removable: true,
                ..RoomMember::default()
            };
            members.insert(1, new);
        }),
        ("somebody went before them", true, |members| {
            members.remove(0);
        }),
        ("they went", false, |members| {
            members.remove(1);
        }),
        ("they are above us now", false, |members| {
            members[1].removable = false;
        }),
    ];
    for (what, stays, change) in news {
        let mut screen = Screen::open((80, 24), "extra: room info member selected", |_| ());
        let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
            panic!("room info");
        };
        let (room_id, mut details) = (info.room_id.clone(), info.details.clone().unwrap());
        screen.key(KeyCode::Delete);
        let asked = ui::question_words(&screen.app);
        assert!(asked.is_some());
        screen.sent();
        change(&mut details.members);
        let event = ManageEvent::Info {
            room_id,
            result: Ok(Box::new(details)),
        };
        screen.app.on_matrix(MatrixEvent::Manage(event));
        screen.draw();
        let asks = ui::question_words(&screen.app);
        assert_eq!(asks, asked.filter(|_| stays), "{what}");
        screen.key(KeyCode::Delete);
        let sent = screen.sent();
        if stays {
            assert!(
                matches!(
                    sent.as_slice(),
                    [MatrixCmd::Manage(ManageCmd::Kick { user_id, .. })]
                        if user_id == "@bob:example.org"
                ),
                "{what}: {sent:?}"
            );
        } else {
            assert!(sent.is_empty(), "{what}: {sent:?}");
        }
    }
}
