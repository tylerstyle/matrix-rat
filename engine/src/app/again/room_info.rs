//! What asks in Room info and in the settings of a room: leaving it, its addresses, and what is
//! deleted there.

use super::people::asking_about_people;
use super::soon_after::SOON;
use super::{SIZES, Screen, press_and_see};
use crate::action::Action;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::manage::{Click, Confirm, InfoRow, RoomSetting, SettingSubview};
use crate::matrix::{ManageCmd, MatrixCmd, RoomDetails};
use crate::modal::Modal;
use crate::model::{ItemRef, RoomKind};
use crate::platform::Platform;
use crate::time::given::GivenClock;
use crate::ui;
use crate::ui::hit::HitId;
use crate::verify::GUARD;

#[test]
fn a_second_tap_on_leave_room_leaves_it() {
    for size in SIZES {
        let mut seen = 0;
        // From any row: the hint of each takes another number of lines.
        for selected in [
            InfoRow::Favourite,
            InfoRow::Invite,
            InfoRow::OwnName,
            InfoRow::Leave,
            InfoRow::Member(0),
        ] {
            let mut screen = Screen::open(size, "extra: room info populated", |app| {
                let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                    panic!("room info");
                };
                info.select(selected);
                info.reveal = true;
            });
            let question = screen.asks("to leave");
            let sent = screen.tap_twice("Leave room", &question, |_| ());
            let Some(sent) = sent else { continue };
            seen += 1;
            assert!(
                matches!(
                    sent.as_slice(),
                    [MatrixCmd::Manage(ManageCmd::Leave { .. })]
                ),
                "{size:?}, {selected:?}: {sent:?}\n{}",
                screen.text()
            );
        }
        assert!(seen > 0, "{size:?}");
    }
}

/// Another button than the one that asks is no answer: the question about an address goes,
/// and is not there again when the change is through.
#[test]
fn a_question_about_an_address_goes_when_something_else_is_pressed() {
    let mut screen = Screen::open(
        (41, 23),
        "extra: room info addresses confirm populated",
        |_| (),
    );
    assert!(ui::question_words(&screen.app).is_some());
    let other = HitId::Do(Action::Manage(Click::AddressPublishAlt(3)));
    let rect = screen.app.hits.rect_of(other);
    let Some(rect) = rect else {
        panic!("{}", screen.text());
    };
    screen.tap((rect.x, rect.y));
    assert_eq!(screen.sent().len(), 1);
    let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
        panic!("room info");
    };
    assert!(info.busy.take().is_some());
    screen.draw();
    assert_eq!(ui::question_words(&screen.app), None, "{}", screen.text());
}

/// The entry of the open menu that is selected.
fn open_at(screen: &Screen) -> usize {
    match &screen.app.modal {
        Some(Modal::Menu(menu)) => menu.selected,
        _ => panic!("menu"),
    }
}

/// The menu of a message stands where it was opened; when the window gets lower, its
/// entries scroll.
#[test]
fn a_second_tap_on_delete_deletes_also_when_the_window_got_lower() {
    for (before, after) in [
        ((41, 31), (41, 12)),
        ((80, 24), (80, 9)),
        ((80, 24), (80, 24)),
    ] {
        let mut screen = Screen::new(before);
        let own = screen
            .app
            .messages()
            .iter()
            .rposition(|message| message.own)
            .unwrap();
        let room = screen.app.active;
        screen.app.rooms[room].messages[own].item = Some(ItemRef::Event("$own".into()));
        screen.app.timeline.selected = Some(own);
        screen.app.set_focus(crate::app::Pane::Timeline);
        screen.draw();
        screen.app.open_menu_by_key();
        screen.draw();
        screen.resize(after);
        // From the end up until it is in sight ("Delete with a reason…" stands below it).
        screen.key(KeyCode::End);
        while screen.find("Delete  ").is_none() {
            screen.key(KeyCode::Up);
            assert_ne!(open_at(&screen), 0, "{after:?}\n{}", screen.text());
        }
        let sent = screen
            .tap_twice("Delete  ", "Again to delete", |_| ())
            .unwrap();
        assert!(
            matches!(sent.as_slice(), [MatrixCmd::Redact { .. }]),
            "{after:?}: {sent:?}\n{}",
            screen.text()
        );
    }
}

/// "Decline", "Withdraw request" and "Leave" are three questions: what the room has become while
/// one was asked has another. One room or another, it is left in the same way.
#[test]
fn a_question_whether_to_leave_goes_when_leaving_is_something_else() {
    let kinds = [
        (RoomKind::Room, RoomKind::Favourite, true),
        (RoomKind::Room, RoomKind::Invite, false),
        (RoomKind::Invite, RoomKind::Knock, false),
        (RoomKind::Invite, RoomKind::Room, false),
        (RoomKind::Knock, RoomKind::Knock, true),
    ];
    let set = |screen: &mut Screen, kind: RoomKind| {
        let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
            panic!("room info");
        };
        info.set_kind(kind);
        info.select(InfoRow::Leave);
        info.reveal = true;
        screen.draw();
    };
    for (before, after, stays) in kinds {
        let mut screen = Screen::open((80, 24), "extra: room info populated", |_| {});
        set(&mut screen, before);
        screen.key(KeyCode::Enter);
        let what = format!("{before:?} to {after:?}\n{}", screen.text());
        assert_eq!(screen.app.row_question(), Some(&Confirm::Leave), "{what}");
        set(&mut screen, after);
        assert_eq!(screen.app.question().is_some(), stays, "{what}");
    }
}

/// The focus goes on to the field or another button: what comes next is not about the address.
#[test]
fn a_question_about_an_address_goes_with_the_focus() {
    for (code, back) in [
        (KeyCode::Tab, KeyCode::BackTab),
        (KeyCode::BackTab, KeyCode::Tab),
        (KeyCode::Right, KeyCode::Left),
    ] {
        let asking = asking_about_people().into_iter();
        let (_, mut screen, del) = asking.into_iter().find(|it| it.0 == "an address").unwrap();
        press_and_see(&mut screen, del);
        assert!(ui::question_words(&screen.app).is_some(), "{code:?}");
        screen.key(code);
        assert_eq!(ui::question_words(&screen.app), None, "{code:?}");
        screen.key(back);
        assert_eq!(ui::question_words(&screen.app), None, "{code:?}");
        screen.sent();
        press_and_see(&mut screen, del);
        let sent = screen.sent();
        assert!(sent.is_empty(), "{code:?}: {sent:?}");
        press_and_see(&mut screen, del);
        assert_eq!(screen.sent().len(), 1, "{code:?}");
    }
}

/// Only the address that is highlighted is asked about, and not where another one stood a
/// moment ago.
#[test]
fn an_address_is_asked_about_where_it_is_highlighted_and_was_seen() {
    let clock = GivenClock::start();
    let asking = asking_about_people().into_iter();
    let (_, mut screen, _) = asking.into_iter().find(|it| it.0 == "an address").unwrap();
    let delete = |at| Action::Manage(Click::AddressDeleteLocal(at));
    let addresses = |screen: &mut Screen, change: fn(&mut RoomDetails)| {
        let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
            panic!("room info");
        };
        let mut details = info.details.clone().unwrap();
        change(&mut details);
        info.set_details(details);
    };
    addresses(&mut screen, |it| {
        it.local_aliases.push("#z:example.org".into());
        it.own_homeserver = None;
    });
    screen.draw();
    clock.pass(GUARD);
    let list = match &screen.app.modal {
        Some(Modal::RoomInfo(info)) => {
            crate::manage::address_entries(info.details.as_ref().unwrap())
        }
        _ => panic!("room info"),
    };
    let z = list.iter().position(|it| it.alias == "#z:example.org");
    assert_ne!(z, Some(3));
    screen.app.perform(delete(z.unwrap()));
    screen.draw();
    assert_eq!(ui::question_words(&screen.app), None, "{}", screen.text());
    screen.app.perform(delete(3));
    screen.draw();
    assert!(
        ui::question_words(&screen.app).is_some(),
        "{}",
        screen.text()
    );
    // The list has changed under the finger.
    screen.app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    addresses(&mut screen, |it| {
        it.local_aliases.insert(0, "#a:example.org".into());
    });
    let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
        panic!("room info");
    };
    let Some(SettingSubview::Addresses { selected, .. }) = info.on_top.page() else {
        panic!("addresses");
    };
    let at = *selected;
    screen.app.perform(delete(at));
    screen.draw();
    assert_eq!(ui::question_words(&screen.app), None, "{}", screen.text());
}

/// The highlight on this row of the settings of a room where the user may change everything.
pub(super) fn at_setting(screen: &mut Screen, setting: RoomSetting) {
    let Some(Modal::RoomInfo(info)) = &mut screen.app.modal else {
        panic!("{}", screen.text());
    };
    info.listed.set(Ok(false));
    info.show_settings(true);
    info.select(InfoRow::Setting(setting));
    assert_eq!(info.current(), Some(InfoRow::Setting(setting)));
}

/// The questions of the room settings open on Cancel. The second of two quick presses leaves
/// them on the screen, as nobody has read them yet, and a later one closes them.
#[test]
fn a_second_enter_does_not_put_a_question_of_the_room_settings_away() {
    let asks = |screen: &Screen| matches!(&screen.app.modal, Some(Modal::RoomInfo(info)) if info.on_top.page().is_some());
    for setting in [RoomSetting::Directory, RoomSetting::Upgrade] {
        for platform in [Platform::Browser, Platform::Terminal] {
            let clock = GivenClock::start();
            let mut screen =
                Screen::on(platform, (80, 24)).with("extra: room info populated", |_| ());
            at_setting(&mut screen, setting);
            screen.draw();
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            assert!(
                asks(&screen),
                "{setting:?}, {platform:?}\n{}",
                screen.text()
            );
            clock.pass(SOON);
            screen.key(KeyCode::Enter);
            assert!(asks(&screen), "{setting:?}, {platform:?}");
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            assert!(!asks(&screen), "{setting:?}, {platform:?}");
        }
    }
}
