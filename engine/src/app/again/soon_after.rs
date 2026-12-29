//! What is pressed right after a question came was often not meant for it: the second tap of a
//! double one, or a key that an on-screen keyboard sends twice. That answers nothing yet; another
//! key or a tap elsewhere counts at once, and so does the same one where the user cannot have
//! slipped.
//!
//! A key that is just held down is in `held_down.rs`.

use std::time::Duration;

use super::{
    Open, SIZES, Screen, acts, answer, click, from_menu, from_palette, moderated, moderated_on,
};
use crate::action::{Action, Pane};
use crate::app::held::Place;
use crate::input::{InputEvent, KeyCode, ShellCommand};
use crate::manage::InfoRow;
use crate::matrix::{EmoteCatalog, EmotePack, ManageCmd, MatrixCmd, MatrixEvent, StickerItem};
use crate::modal::{Modal, Setting};
use crate::model::{ItemRef, PollAnswer, PollInfo};
use crate::platform::Platform;
use crate::time::given::GivenClock;
use crate::ui::hit::HitId;
use crate::verify::GUARD;

/// An entry of a message's menu that opens a window with a question.
const ASKS_IN_A_WINDOW: &str = "Delete with a reason";

/// Selects an own message.
fn select_own(screen: &mut Screen) {
    let room = screen.app.active;
    let messages = &mut screen.app.rooms[room].messages;
    let own = messages.iter().rposition(|message| message.own).unwrap();
    messages[own].item = Some(ItemRef::Event("$own".into()));
    screen.app.timeline.selected = Some(own);
    screen.app.set_focus(crate::app::Pane::Timeline);
    screen.draw();
}

/// The menu of an own message, with [`ASKS_IN_A_WINDOW`] selected.
pub(super) fn with_a_menu(size: (u16, u16)) -> Screen {
    let mut screen = Screen::new(size);
    select_own(&mut screen);
    screen.app.open_menu_by_key();
    screen.draw();
    screen.key(KeyCode::End);
    loop {
        let Some(Modal::Menu(menu)) = &screen.app.modal else {
            panic!("{size:?}\n{}", screen.text());
        };
        if menu.items[menu.selected]
            .label
            .starts_with(ASKS_IN_A_WINDOW)
        {
            return screen;
        }
        assert_ne!(menu.selected, 0, "{size:?}\n{}", screen.text());
        screen.key(KeyCode::Up);
    }
}

/// A window that asks, opened with a click on an entry of a menu: the second one of a double
/// click neither answers it nor puts it away, wherever its buttons are.
#[test]
fn the_second_tap_of_a_double_one_settles_nothing_in_the_window_it_opened() {
    for size in SIZES {
        let mut screen = with_a_menu(size);
        let at = screen.find(ASKS_IN_A_WINDOW).unwrap();
        screen.tap(at);
        let asks = |screen: &Screen| matches!(screen.app.modal, Some(Modal::ReasonConfirm(_)));
        assert!(asks(&screen), "{size:?}\n{}", screen.text());
        screen.sent();
        for (column, row) in [at, (at.0 + 1, at.1), (at.0, at.1.saturating_sub(1))] {
            screen.app.click_right_after();
            screen.tap((column, row));
            let sent = screen.sent();
            assert!(sent.is_empty(), "{size:?}: {sent:?}");
            assert!(asks(&screen), "{size:?}\n{}", screen.text());
        }
    }
}

/// It is the second one of a double click only where the first one was: whoever goes on
/// elsewhere means that, however quickly. And a question that is long there has another click
/// answer it, also after one that was too quick.
#[test]
fn a_quick_tap_elsewhere_counts_and_a_later_one_answers() {
    let clock = GivenClock::start();
    let opened = || {
        Screen::open((80, 24), "extra: room info populated", |app| {
            let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                panic!("room info");
            };
            info.select(InfoRow::Leave);
            info.reveal = true;
        })
    };
    let leaves = |sent: &[MatrixCmd]| {
        let leaves = |sent: &MatrixCmd| matches!(sent, MatrixCmd::Manage(ManageCmd::Leave { .. }));
        sent.iter().any(leaves)
    };
    let asks = |screen: &Screen| screen.app.asks_again().is_some();

    let mut screen = opened();
    let at = screen.find("Leave room").unwrap();
    screen.tap(at);
    assert!(asks(&screen), "{}", screen.text());
    let esc = screen.app.hits.rect_of(HitId::PopupEscape).unwrap();
    screen.tap((esc.x, esc.y));
    assert!(!asks(&screen), "{}", screen.text());

    let mut screen = opened();
    let at = screen.find("Leave room").unwrap();
    screen.tap(at);
    let quick = GUARD / 4;
    for _ in 0..3 {
        clock.pass(quick);
        screen.tap(at);
        let sent = screen.sent();
        assert!(!leaves(&sent), "{sent:?}");
        assert!(asks(&screen), "{}", screen.text());
    }
    // (Counted from the one that asked, not from the last.)
    clock.pass(quick);
    screen.tap(at);
    let sent = screen.sent();
    assert!(leaves(&sent), "{sent:?}\n{}", screen.text());
}

/// On the key bar the key beside is another key, which counts at once, also after one that
/// opened a window with a question. The same key right after that answers nothing.
#[test]
fn the_key_beside_the_one_that_asked_counts_at_once() {
    use crate::keybar::{BarKey, LatchState};

    let mut screen = with_a_menu((41, 23));
    let bar = |screen: &Screen, key: BarKey| {
        let at = screen.app.hits.rect_of(HitId::KeyBar(key));
        let at = at.unwrap_or_else(|| panic!("{key:?}\n{}", screen.text()));
        (at.x, at.y)
    };
    let asks = |screen: &Screen| matches!(screen.app.modal, Some(Modal::ReasonConfirm(_)));
    screen.tap(bar(&screen, BarKey::Enter));
    assert!(asks(&screen), "{}", screen.text());
    screen.sent();
    screen.app.click_right_after();
    let enter = bar(&screen, BarKey::Enter);
    screen.tap(enter);
    let sent = screen.sent();
    assert!(sent.is_empty(), "{sent:?}");
    assert!(asks(&screen), "{}", screen.text());
    let beside = bar(&screen, BarKey::Alt);
    assert!(beside.0.abs_diff(enter.0) <= 4, "{beside:?} {enter:?}");
    assert_eq!(screen.app.key_bar_latch.alt, LatchState::Off);
    screen.app.click_right_after();
    screen.tap(beside);
    assert_eq!(screen.app.key_bar_latch.alt, LatchState::Latched);
    assert!(asks(&screen), "{}", screen.text());
}

/// Nor is a key of the bar the second one of a double click on what stands right above it and
/// opened a window, though its other neighbours are.
#[test]
fn a_key_under_what_opened_a_question_counts_at_once() {
    use crate::keybar::BarKey;

    let mut screen = Screen::new((41, 23));
    let bar = screen.app.hits.rect_of(HitId::KeyBar(BarKey::Alt)).unwrap();
    let above = (bar.x, bar.y - 1);
    screen.tap(above);
    // (Nothing is there to click on: as if that had opened it.)
    assert!(screen.app.modal.is_none(), "{}", screen.text());
    select_own(&mut screen);
    screen.app.perform(Action::DeleteWithReason);
    screen.draw();
    let asks = matches!(screen.app.modal, Some(Modal::ReasonConfirm(_)));
    assert!(asks, "{}", screen.text());
    screen.app.click_right_after();
    assert!(screen.app.is_second_click(&click(above)));
    assert!(
        screen
            .app
            .is_second_click(&click((above.0 + 1, above.1 - 1)))
    );
    let bar = screen.app.hits.rect_of(HitId::KeyBar(BarKey::Alt)).unwrap();
    assert_eq!((bar.x, bar.y - 1), above, "{}", screen.text());
    assert!(!screen.app.is_second_click(&click((bar.x, bar.y))));
}

/// The same for a question in the window that was open already.
#[test]
fn the_key_that_asked_answers_nothing_right_after() {
    use crate::keybar::BarKey;

    let mut screen = Screen::open((41, 23), "extra: room info populated", |app| {
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("room info");
        };
        info.select(InfoRow::Leave);
        info.reveal = true;
    });
    let key = |screen: &Screen, key: BarKey| {
        let at = screen.app.hits.rect_of(HitId::KeyBar(key));
        let at = at.unwrap_or_else(|| panic!("{key:?}\n{}", screen.text()));
        (at.x, at.y)
    };
    let asks = |screen: &Screen| screen.app.asks_again().is_some();
    let enter = key(&screen, BarKey::Enter);
    screen.tap(enter);
    assert!(asks(&screen), "{}", screen.text());
    screen.sent();
    screen.app.click_right_after();
    screen.tap(enter);
    let sent = screen.sent();
    assert!(sent.is_empty(), "{sent:?}");
    assert!(asks(&screen), "{}", screen.text());
    screen.app.click_right_after();
    screen.tap(key(&screen, BarKey::Up));
    assert!(!asks(&screen), "{}", screen.text());
}

/// The page does not bring a finger on the key bar as a click, but as the key it stands for. Two
/// quick taps are a double tap all the same; a moment later, or with a key of a keyboard, the
/// question is answered.
#[test]
fn a_finger_on_the_key_bar_that_asked_answers_nothing_right_after() {
    use crate::keybar::BarKey;

    fn finger(screen: &mut Screen, key: BarKey) -> Vec<MatrixCmd> {
        if let Some(event) = screen.app.press_bar_key(key) {
            screen.app.on_event(event);
        }
        screen.draw();
        screen.sent()
    }
    let leaves = |sent: &[MatrixCmd]| !sent.is_empty();
    let asks = |screen: &Screen| screen.app.asks_again().is_some();
    for by_keyboard in [false, true] {
        let mut screen = Screen::open((41, 23), "extra: room info populated", |app| {
            let Some(Modal::RoomInfo(info)) = &mut app.modal else {
                panic!("room info");
            };
            info.select(InfoRow::Leave);
            info.reveal = true;
        });
        screen.sent();
        // (An arrow and back: a tap that asked nothing keeps none away.)
        finger(&mut screen, BarKey::Up);
        finger(&mut screen, BarKey::Down);
        for _ in 0..3 {
            let sent = finger(&mut screen, BarKey::Enter);
            assert!(!leaves(&sent), "{sent:?}");
            assert!(asks(&screen), "{}", screen.text());
            screen.app.click_right_after();
        }
        let sent = if by_keyboard {
            screen.key(KeyCode::Enter);
            screen.sent()
        } else {
            screen.app.clicks_apart();
            finger(&mut screen, BarKey::Enter)
        };
        assert!(leaves(&sent), "{}", screen.text());
    }
}

/// The same for an on-screen keyboard, whose Enter comes as a command of the page.
#[test]
fn a_second_enter_of_an_on_screen_keyboard_does_not_answer_what_the_first_asked() {
    let clock = GivenClock::start();
    let mut screen = moderated((41, 31));
    screen.app.composer.set_text("/ban @bob:example.org spam");
    let enter = InputEvent::Shell(ShellCommand::Submit);
    screen.app.on_event(enter.clone());
    screen.draw();
    screen.app.on_event(enter.clone());
    screen.draw();
    let sent = screen.sent();
    assert!(!acts(&sent), "{sent:?}");
    clock.pass(GUARD);
    screen.app.on_event(enter);
    let sent = screen.sent();
    assert!(acts(&sent), "{sent:?}\n{}", screen.text());
}

/// Who goes on with something else in the window means it: the next Enter counts at once.
#[test]
fn enter_answers_at_once_after_another_key() {
    let _clock = GivenClock::start();
    let mut screen = moderated((80, 24));
    screen.app.composer.set_text("/ban @bob:example.org");
    screen.key(KeyCode::Enter);
    screen.key(KeyCode::Char('x'));
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(
        matches!(
            sent.as_slice(),
            [MatrixCmd::Manage(ManageCmd::Ban { reason: Some(reason), .. })] if reason == "x"
        ),
        "{sent:?}"
    );
}

/// So does who types into the page's own field, pastes, or presses a button of the mouse. That
/// the page says once more what is in its field is nothing that was done.
#[test]
fn enter_answers_at_once_after_something_was_typed_pasted_or_clicked() {
    let edit = |text: &str| InputEvent::Edit {
        text: text.to_owned(),
        cursor: text.len(),
    };
    for (what, event, reason) in [
        ("typed", edit("spam"), Some("spam")),
        ("pasted", InputEvent::Paste("spam".into()), Some("spam")),
        ("nothing", edit(""), None),
    ] {
        let _clock = GivenClock::start();
        let mut screen = moderated((80, 24));
        screen.app.composer.set_text("/ban @bob:example.org");
        screen.key(KeyCode::Enter);
        screen.app.on_event(event);
        screen.draw();
        screen.key(KeyCode::Enter);
        let sent = screen.sent();
        match (reason, sent.as_slice()) {
            (Some(typed), [MatrixCmd::Manage(ManageCmd::Ban { reason, .. })]) => {
                assert_eq!(reason.as_deref(), Some(typed), "{what}");
            }
            (None, []) => assert!(screen.app.modal.is_some(), "{what}"),
            _ => panic!("{what}: {sent:?}\n{}", screen.text()),
        }
    }
    // The window goes with a click beside it, and another one comes by the mouse.
    let _clock = GivenClock::start();
    let mut screen = moderated((80, 24));
    screen.app.composer.set_text("/ban @bob:example.org spam");
    screen.key(KeyCode::Enter);
    let asked = screen.app.modal.clone();
    screen.tap((0, 0));
    assert!(screen.app.modal.is_none(), "{}", screen.text());
    screen.app.modal = asked;
    screen.draw();
    screen.sent();
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(acts(&sent), "{sent:?}\n{}", screen.text());
}

/// Whoever presses Enter again within a moment in a window that opened with the first one.
pub(super) const SOON: Duration = Duration::from_millis(150);

/// The windows where Enter at once sends what others see, or takes something back: what each
/// is opened with, always by an Enter.
pub(super) fn sending_windows() -> [(&'static str, Open); 6] {
    [
        ("stickers", |screen| {
            screen.app.composer.set_text("/sticker");
            screen.key(KeyCode::Enter);
            let room_id = Some(screen.app.rooms[screen.app.active].id.clone());
            let catalog = EmoteCatalog {
                packs: vec![EmotePack {
                    id: "pack".into(),
                    name: "Pack".into(),
                    stickers: vec![StickerItem {
                        shortcode: "cat".into(),
                        name: "cat".into(),
                        url: "mxc://example.org/cat".into(),
                        pack_name: "Pack".into(),
                        dimensions: None,
                        size: None,
                        mime: None,
                    }],
                    ..EmotePack::default()
                }],
            };
            let packs = MatrixEvent::EmotePacks { room_id, catalog };
            screen.app.on_matrix(packs);
            assert!(matches!(screen.app.modal, Some(Modal::Stickers(_))));
        }),
        ("a vote", |screen| {
            let room = screen.app.active;
            screen.app.rooms[room].messages[0].poll = Some(PollInfo {
                question: "Lunch?".into(),
                max_selections: 1,
                answers: vec![PollAnswer {
                    id: "a".into(),
                    text: "Pizza".into(),
                    votes: 0,
                    own: false,
                }],
                ..PollInfo::default()
            });
            from_menu(screen, "Vote in poll");
            assert!(matches!(screen.app.modal, Some(Modal::PollVote(_))));
        }),
        ("an emoji as a reaction", |screen| {
            from_menu(screen, "React");
            assert!(matches!(screen.app.modal, Some(Modal::Emoji(_))));
        }),
        ("the quick reactions", |screen| {
            let room = screen.app.active;
            let message = &mut screen.app.rooms[room].messages[0];
            message.item = Some(ItemRef::Event("$1:example.org".into()));
            screen.app.focus = Pane::Timeline;
            screen.app.timeline.selected = Some(0);
            from_palette(screen, "React with an emoji");
            let text = screen.text();
            assert!(
                matches!(screen.app.modal, Some(Modal::QuickReact(_))),
                "{text}"
            );
        }),
        ("the ignored users", |screen| {
            let bob = vec!["@bob:example.org".to_owned()];
            screen.app.on_matrix(MatrixEvent::IgnoredUsers(bob));
            from_palette(screen, "Ignored users");
            let text = screen.text();
            assert!(
                matches!(screen.app.modal, Some(Modal::IgnoredUsers(_))),
                "{text}"
            );
        }),
        ("a room to forward to", |screen| {
            from_menu(screen, "Forward");
            let picks = matches!(&screen.app.modal, Some(Modal::Palette(p)) if p.pick.is_some());
            assert!(picks, "{}", screen.text());
        }),
    ]
}

/// Enter and at once Enter again, in a menu, the settings, the palette and the room info: where
/// a held key is said to be held the second one counts, as it was pressed. Where it is not, it
/// does after a moment.
#[test]
fn a_second_enter_counts_at_once_where_a_held_one_is_told_from_it() {
    /// What opens the window with an Enter; whether the next one has done something there.
    type Case = (&'static str, Open, fn(&mut Screen) -> bool);
    let cases: [Case; 4] = [
        (
            "menu",
            |screen| {
                screen.app.focus = Pane::Timeline;
                screen.app.timeline.selected = Some(0);
                let room = screen.app.active;
                let message = &mut screen.app.rooms[room].messages[0];
                message.item = Some(ItemRef::Event("$1:example.org".into()));
                from_palette(screen, "Menu for ");
                let Some(Modal::Menu(menu)) = &screen.app.modal else {
                    panic!("{}", screen.text());
                };
                assert_eq!(menu.items[menu.selected].label, "Reply");
            },
            |screen| screen.app.modal.is_none(),
        ),
        (
            "settings",
            |screen| {
                from_palette(screen, "Settings");
                let Some(Modal::Settings(menu)) = &screen.app.modal else {
                    panic!("{}", screen.text());
                };
                assert_eq!(menu.current(), Setting::Theme);
            },
            |screen| screen.app.setting_value(Setting::Theme) != "rat-dark",
        ),
        (
            "palette",
            |screen| {
                screen.app.perform(Action::OpenPalette);
                screen.draw();
                screen.app.note_enter(Place::Pane(screen.app.focus));
            },
            |screen| !matches!(screen.app.modal, Some(Modal::Palette(_))),
        ),
        (
            "room info",
            |screen| {
                from_palette(screen, "Room info");
                let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
                    panic!("{}", screen.text());
                };
                assert_eq!(info.current(), Some(InfoRow::Favourite));
            },
            |screen| {
                screen
                    .sent()
                    .iter()
                    .any(|sent| matches!(sent, MatrixCmd::Manage(ManageCmd::SetFavourite { .. })))
            },
        ),
    ];
    for (window, open, went_on) in cases {
        for platform in [Platform::Browser, Platform::Terminal] {
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            open(&mut screen);
            assert!(!went_on(&mut screen), "{window}, {platform:?}");
            clock.pass(SOON);
            screen.key(KeyCode::Enter);
            let told = platform == Platform::Browser;
            assert_eq!(
                went_on(&mut screen),
                told,
                "{window}, {platform:?}\n{}",
                screen.text()
            );
            if !told {
                clock.pass(GUARD);
                screen.key(KeyCode::Enter);
                assert!(went_on(&mut screen), "{window}\n{}", screen.text());
            }
        }
    }
}

/// A question is not answered by the second of two quick presses, wherever it is asked, and
/// nothing goes to others by it: nobody has read yet what it is about.
#[test]
fn a_second_enter_settles_nothing_that_nobody_has_read() {
    fn ask(screen: &mut Screen, command: &str) {
        screen.app.composer.set_text(command);
        screen.key(KeyCode::Enter);
        answer(screen);
    }
    let questions: [(&str, Open); 4] = [
        ("ban", |screen| ask(screen, "/ban @bob:example.org spam")),
        ("invite", |screen| ask(screen, "/invite @bob:example.org")),
        ("join", |screen| ask(screen, "/join #party:example.org")),
        ("archive", |screen| ask(screen, "/archive")),
    ];
    for (window, open) in questions.into_iter().chain(sending_windows()) {
        for platform in [Platform::Browser, Platform::Terminal] {
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            open(&mut screen);
            screen.sent();
            for _ in 0..2 {
                clock.pass(SOON);
                screen.key(KeyCode::Enter);
                let sent = screen.sent();
                assert!(!acts(&sent), "{window}, {platform:?}: {sent:?}");
                assert!(screen.app.modal.is_some(), "{window}, {platform:?}");
            }
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(acts(&sent), "{window}, {platform:?}: {sent:?}");
        }
    }
}

/// An emoji for the draft is seen by nobody yet: there a second press counts at once, too,
/// where it is known to be one.
#[test]
fn a_second_enter_takes_an_emoji_for_the_draft() {
    for platform in [Platform::Browser, Platform::Terminal] {
        let clock = GivenClock::start();
        let mut screen = moderated_on(platform, (80, 24));
        screen.app.focus = Pane::Composer;
        from_palette(&mut screen, "Emoji picker");
        assert!(
            matches!(screen.app.modal, Some(Modal::Emoji(_))),
            "{}",
            screen.text()
        );
        clock.pass(SOON);
        screen.key(KeyCode::Enter);
        let told = platform == Platform::Browser;
        assert_eq!(!screen.app.composer.is_empty(), told, "{platform:?}");
    }
}
