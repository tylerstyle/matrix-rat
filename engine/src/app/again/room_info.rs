//! What asks in Room info and in the settings of a room: leaving it, its addresses, and what is
//! deleted there.

use super::people::asking_about_people;
use super::soon_after::SOON;
use super::{SIZES, Screen, press_and_see};
use crate::action::Action;
use crate::app::question::NO_ROOM;
use crate::app::voice::VoiceNote;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::manage::{Click, Confirm, InfoRow, RoomSetting, SettingSubview};
use crate::matrix::{ManageCmd, MatrixCmd, MatrixEvent, Queued, RoomDetails};
use crate::modal::Modal;
use crate::model::{ItemRef, RoomKind};
use crate::platform::Platform;
use crate::time::given::GivenClock;
use crate::ui;
use crate::ui::hit::HitId;
use crate::upload::Chosen;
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

/// All that a question to leave can have to say, in a window of any size: either what is lost was
/// to be read, in full or in few words, or nothing is asked, the app says why, and no Enter leaves.
#[test]
fn nobody_leaves_a_room_without_having_read_what_is_lost() {
    let everything =
        "128 messages, 12 voice messages, 34 files and 56 drafts not sent yet are lost";
    let everything_in_short = "lost: 174 unsent, 56 drafts";
    let (unknown, unknown_in_short) = (
        "messages not sent yet may be lost",
        "lost: maybe unsent messages",
    );
    let _clock = GivenClock::start();
    let mut refused = Vec::new();
    // (In the terminal it is "Enter again", which is wider than "Tap again".)
    let platforms = [Platform::Browser, Platform::Terminal].into_iter();
    let each = platforms.flat_map(|on| [(on, true), (on, false)]);
    let each = each.flat_map(|(on, all)| [(on, all, true), (on, all, false)]);
    for (on, all, older) in each {
        let (full, short) = match all {
            true => (everything, everything_in_short),
            false => (unknown, unknown_in_short),
        };
        for width in (20..=48).chain([56, 60, 64, 72, 80, 100]) {
            for height in (6..=16).chain([20, 24, 30]) {
                let size = (width, height);
                let mut screen = asks_to_leave(on, size, all, older);
                let words = super::words_in_window(&screen);
                let keys = format!("{}, Esc to stay", screen.asks("to leave"));
                let reads = [full, short].map(|lost| words.contains(&format!("{keys} · {lost}")));
                let asks = screen.app.window_asks().is_some();
                assert_eq!(asks, reads != [false; 2], "{size:?}\n{}", screen.text());
                if !asks {
                    refused.push((on, size));
                    let told = screen.app.toast.as_ref().map(|(text, _)| text.as_str());
                    assert_eq!(told, Some(NO_ROOM), "{size:?}\n{}", screen.text());
                }
                // It says that the older versions are left, too, as soon as there is any room for it
                // (at 41x16 the window has three rows).
                if older && width >= 41 && height >= 20 {
                    let too = "its older versions are left, too";
                    assert!(words.contains(too), "{size:?}\n{}", screen.text());
                }
                screen.sent();
                screen.app.after_a_pause();
                screen.key(KeyCode::Enter);
                let sent = screen.sent();
                let leaves =
                    |it: &MatrixCmd| matches!(it, MatrixCmd::Manage(ManageCmd::Leave { .. }));
                assert_eq!(sent.iter().any(leaves), asks, "{size:?}\n{}", screen.text());
            }
        }
    }
    // Only where there is hardly a window at all, or a narrow one of three rows. (That is with the
    // longest words: fewer need less.)
    let small = |(on, (width, height)): &(Platform, (u16, u16))| {
        let narrow = if *on == Platform::Terminal { 39 } else { 37 };
        *width < 24 || *height < 8 || (*width < narrow && *height < 20)
    };
    let others: Vec<_> = refused.iter().filter(|size| !small(size)).collect();
    assert!(others.is_empty(), "{others:?}");
}

/// The window gets another size while the question stands, as when the keyboard of a phone opens. It
/// stands on only where all that is lost can be read there, too. Else no Enter leaves; and in a large
/// window again, Enter asks as if nothing had been.
#[test]
fn a_question_to_leave_stands_in_another_size_only_if_it_can_be_read_there() {
    let _clock = GivenClock::start();
    let reads = |screen: &Screen| {
        let words = super::words_in_window(screen);
        let keys = format!("{}, Esc to stay", screen.asks("to leave"));
        let full = "128 messages, 12 voice messages, 34 files and 56 drafts not sent yet are lost";
        let lost = [full, "lost: 174 unsent, 56 drafts"];
        let mut lost = lost.map(|lost| format!("{keys} \u{b7} {lost}")).into_iter();
        lost.any(|said| words.contains(&said))
    };
    let leaves = |screen: &mut Screen| {
        screen.sent();
        screen.app.after_a_pause();
        screen.key(KeyCode::Enter);
        let is_it = |it: &MatrixCmd| matches!(it, MatrixCmd::Manage(ManageCmd::Leave { .. }));
        screen.sent().iter().any(is_it)
    };
    let (mut stood, mut went) = (0, 0);
    for on in [Platform::Browser, Platform::Terminal] {
        for width in [20, 22, 24, 30, 36, 41, 48, 60, 80] {
            for height in [6, 7, 8, 10, 12, 16, 24] {
                let size = (width, height);
                let mut screen = asks_to_leave(on, (80, 24), true, true);
                assert!(screen.app.window_asks().is_some() && reads(&screen));
                screen.resize(size);
                let stands = screen.app.window_asks().is_some();
                if stands {
                    stood += 1;
                    assert!(reads(&screen), "{on:?}, {size:?}\n{}", screen.text());
                    assert!(leaves(&mut screen), "{on:?}, {size:?}\n{}", screen.text());
                    continue;
                }
                went += 1;
                assert!(!leaves(&mut screen), "{on:?}, {size:?}\n{}", screen.text());
                let asks = screen.app.window_asks().is_some();
                assert_eq!(asks, reads(&screen), "{on:?}, {size:?}\n{}", screen.text());
                screen.resize((80, 24));
                if screen.app.window_asks().is_none() {
                    assert!(!leaves(&mut screen), "{on:?}, {size:?}\n{}", screen.text());
                }
                assert!(reads(&screen), "{on:?}, {size:?}\n{}", screen.text());
                assert!(leaves(&mut screen), "{on:?}, {size:?}\n{}", screen.text());
            }
        }
    }
    assert!(stood > 0 && went > 0, "{stood}, {went}");
}

/// The window about a room in which `all` kinds of things wait, or nobody knows of any, with the
/// question whether to leave it, as it is drawn. `older`: other versions of it are left, too.
fn asks_to_leave(on: Platform, size: (u16, u16), all: bool, older: bool) -> Screen {
    let mut screen = Screen::open(size, "extra: room info populated", |app| {
        if on == Platform::Terminal {
            app.set_platform(on);
            app.set_key_bar(false);
        }
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("room info");
        };
        info.select(InfoRow::Leave);
        info.reveal = true;
        if let Some(details) = &mut info.details {
            details.older_rooms = older;
        }
        app.ask_what_leaving_loses();
    });
    if all {
        let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
            panic!("room info");
        };
        let room = info.room_id.clone();
        let here = (room.clone(), None);
        let file = Chosen {
            source: std::path::PathBuf::from("/rat.png").into(),
            name: "rat.png".to_owned(),
            size: 1,
        };
        let files = vec![file; 34];
        screen.app.attach.pending.insert(here.clone(), files);
        for _ in 0..12 {
            let voice = VoiceNote::from_bytes(b"OggS".to_vec(), GUARD, vec![1]);
            screen.app.attach.add_voice(here.clone(), voice, 4);
        }
        let threads = (0..56).map(|n| (room.clone(), Some(format!("$root{n}"))));
        screen.app.on_matrix(MatrixEvent::Queued {
            request: screen.app.queued_request(),
            queued: Queued::Something(128),
            drafts: threads.collect(),
        });
    }
    screen.draw();
    screen.key(KeyCode::Enter);
    screen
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
