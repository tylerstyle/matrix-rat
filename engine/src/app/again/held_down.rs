//! A key that is held down repeats itself. In a list that is what the user wants, but it answers no
//! question, leaves no window that just opened, and quits nothing.
//!
//! What it does in the message box is in `message_box.rs`.

use std::time::Duration;

use super::everywhere::everything_that_asks;
use super::room_info::at_setting;
use super::soon_after::sending_windows;
use super::{HELD, Open, Screen, acts, answer, hold, hold_enter, moderated, moderated_on};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::held::Place;
use crate::app::inventory::{extra_sweep_fixtures, fixtures};
use crate::app::question::About;
use crate::images::{Graphics, ImageStore};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::manage::{InfoRow, RoomSetting, SettingSubview};
use crate::matrix::{
    DeviceTrust, Identity, ManageCmd, MatrixCmd, MatrixEvent, RecoveryStatus, Security,
};
use crate::menu::Anchor;
use crate::modal::Modal;
use crate::model::{ItemRef, MsgKind};
use crate::platform::Platform;
use crate::time::given::GivenClock;
use crate::ui;
use crate::verify::GUARD;

/// A slash command that asks is run by an Enter, which is still down when the question
/// stands. It is answered by the next one, after a moment.
#[test]
fn an_enter_that_is_held_down_does_not_answer_what_its_command_asks() {
    for command in [
        "/leave",
        "/kick @bob:example.org",
        "/ban @bob:example.org spam",
        "/unban @bob:example.org",
        "/ignore @bob:example.org",
        "/invite @bob:example.org",
        "/join #party:example.org",
        "/archive",
    ] {
        for (platform, kind) in HELD {
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            screen.app.composer.set_text(command);
            screen.key(KeyCode::Enter);
            answer(&mut screen);
            hold_enter(&mut screen, &clock, kind);
            let sent = screen.sent();
            assert!(!acts(&sent), "{command}, {platform:?} {kind:?}: {sent:?}");
            assert!(
                screen.app.modal.is_some(),
                "{command}, {platform:?} {kind:?}"
            );
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(
                acts(&sent),
                "{command}, {platform:?} {kind:?}: {sent:?}\n{}",
                screen.text()
            );
        }
    }
}

/// An Enter in the palette or a menu opens a window, and asks there while it stays down.
#[test]
fn an_enter_that_is_held_down_in_the_palette_or_a_menu_answers_nothing() {
    for (platform, kind) in HELD {
        let clock = GivenClock::start();
        let mut screen = moderated_on(platform, (80, 24));
        screen.app.perform(Action::OpenPalette);
        for c in "Leave ".chars() {
            screen.key(KeyCode::Char(c));
        }
        screen.key(KeyCode::Enter);
        assert!(matches!(screen.app.modal, Some(Modal::RoomInfo(_))));
        hold_enter(&mut screen, &clock, kind);
        let sent = screen.sent();
        assert!(
            !acts(&sent),
            "{platform:?} {kind:?}: {sent:?}\n{}",
            screen.text()
        );

        let mut screen = moderated_on(platform, (80, 24));
        let room = screen.app.active;
        let messages = &mut screen.app.rooms[room].messages;
        let theirs = messages
            .iter()
            .rposition(|message| !message.own && message.kind == MsgKind::Text)
            .unwrap();
        messages[theirs].item = Some(ItemRef::Event("$1:example.org".into()));
        messages[theirs].sender_id = Some("@bob:example.org".into());
        screen.app.open_message_menu(theirs, Anchor::at(10, 10));
        let Some(Modal::Menu(menu)) = &mut screen.app.modal else {
            panic!("{}", screen.text());
        };
        menu.selected = menu
            .items
            .iter()
            .position(|item| item.label.starts_with("Report"))
            .unwrap();
        screen.draw();
        screen.key(KeyCode::Enter);
        assert!(matches!(screen.app.modal, Some(Modal::Report(_))));
        hold_enter(&mut screen, &clock, kind);
        let sent = screen.sent();
        assert!(
            !acts(&sent),
            "{platform:?} {kind:?}: {sent:?}\n{}",
            screen.text()
        );
    }
}

/// A question asked in the window itself is answered at once by another press, but never by
/// a key that is said to be held.
#[test]
fn an_enter_that_is_held_down_on_a_row_asks_and_does_not_answer() {
    let clock = GivenClock::start();
    let mut screen = Screen::open((80, 24), "extra: room info populated", |app| {
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("room info");
        };
        info.select(InfoRow::Leave);
        info.reveal = true;
    });
    screen.key(KeyCode::Enter);
    hold_enter(&mut screen, &clock, KeyEventKind::Repeat);
    let sent = screen.sent();
    assert!(!acts(&sent), "{sent:?}");
    let question = screen.asks("to leave, Esc to stay");
    assert_eq!(ui::question_words(&screen.app), Some(question));
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(acts(&sent), "{sent:?}\n{}", screen.text());
}

/// Every window there is, opened by an Enter that stays down: the window stands there as it
/// opened, and nothing was sent.
#[test]
fn an_enter_that_is_held_down_does_nothing_in_the_window_it_opened() {
    // Where the terminal does not say of a key that it is held, it goes on in these, which
    // show something then.
    const GOES_ON: [&str; 2] = ["details facts", "threads"];
    let mut moved: Vec<String> = Vec::new();
    let mut windows = 0;
    for fixture in fixtures().into_iter().chain(extra_sweep_fixtures()) {
        for (platform, kind) in HELD {
            let clock = GivenClock::start();
            let open = || Screen::on(platform, (80, 24)).with(fixture.name, |_| ());
            let mut screen = open();
            // (Whether a message goes is asked by Esc, and any other key says no.)
            if screen.app.window_open().is_none() || screen.app.asks_to_drop() {
                continue;
            }
            windows += 1;
            screen.sent();
            screen.app.note_enter(Place::Pane(screen.app.focus));
            // The same window, where nothing is held.
            let mut still = open();
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            clock.pass(Duration::from_millis(500));
            for _ in 0..12 {
                screen
                    .app
                    .on_event(InputEvent::Key(KeyEvent { kind, ..enter }));
                clock.pass(Duration::from_millis(40));
            }
            screen.draw();
            still.draw();
            let sent = screen.sent();
            let same = screen.text() == still.text() && sent.is_empty();
            let goes_on = kind == KeyEventKind::Press && GOES_ON.contains(&fixture.name);
            if same == goes_on {
                moved.extend([format!(
                    "{} ({platform:?} {kind:?}): {sent:?}",
                    fixture.name
                )]);
            }
        }
    }
    assert!(windows > 225, "{windows}");
    assert!(moved.is_empty(), "{}", moved.join("\n"));
}

/// Del, and whatever else asks at a row, answers as another press, and never as a key that is
/// said to be held.
#[test]
fn a_key_that_is_held_down_on_a_row_asks_and_does_not_answer() {
    for (what, mut screen, key) in everything_that_asks() {
        // (To Enter it does not come at all: see the tests of that.)
        if key.code == KeyCode::Enter {
            continue;
        }
        let clock = GivenClock::start();
        screen.sent();
        screen.app.on_event(InputEvent::Key(key));
        screen.draw();
        let kind = KeyEventKind::Repeat;
        hold(&mut screen, &clock, KeyEvent { kind, ..key });
        let sent = screen.sent();
        assert!(
            sent.is_empty(),
            "{what}: the key that asked goes on to answer while it is held. By `App::pressed` in \
             engine/src/app/question.rs none does. What asks in its own way is named in \
             `key_answers` in engine/src/app/held.rs. {sent:?}"
        );
        screen.app.on_event(InputEvent::Key(key));
        let sent = screen.sent();
        assert_eq!(sent.len(), 1, "{what}: {sent:?}\n{}", screen.text());
    }
}

/// A saved message with a reminder goes with a second press, from its list and from the room.
#[test]
fn a_key_that_is_held_down_takes_no_reminder_away() {
    let saved = |screen: &Screen| screen.app.bookmarks.store.items().len();
    for list in [true, false] {
        let clock = GivenClock::start();
        let mut screen = Screen::new((80, 24));
        screen.app.focus = Pane::Timeline;
        let room = screen.app.active;
        screen.app.rooms[room].messages[0].item = Some(ItemRef::Event("$1:example.org".into()));
        screen.app.timeline.selected = Some(0);
        screen.key(KeyCode::Char('b'));
        assert_eq!(saved(&screen), 1);
        let item = screen.app.bookmarks.store.items()[0].clone();
        let tomorrow = screen.app.bookmarks.clock.now_secs() + 86_400;
        let store = &mut screen.app.bookmarks.store;
        store.set_reminder(&item.room_id, &item.event_id, Some(tomorrow));
        let code = if list {
            screen.app.perform(Action::OpenSaved);
            screen.draw();
            clock.pass(GUARD);
            KeyCode::Delete
        } else {
            KeyCode::Char('b')
        };
        screen.key(code);
        let kind = KeyEventKind::Repeat;
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        hold(&mut screen, &clock, KeyEvent { kind, ..key });
        let kept = screen.app.bookmarks.store.items();
        assert_eq!(kept.len(), 1, "list: {list}");
        assert_eq!(kept[0].remind_at, Some(tomorrow), "list: {list}");
        screen.key(code);
        assert_eq!(saved(&screen), 0, "list: {list}\n{}", screen.text());
    }
}

/// Text is still deleted by a key that is held.
#[test]
fn del_that_is_held_down_in_a_field_deletes_on() {
    let clock = GivenClock::start();
    let mut screen = moderated((80, 24));
    screen.app.composer.set_text("/ban @bob:example.org spam");
    screen.key(KeyCode::Enter);
    screen.key(KeyCode::Home);
    let del = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
    let kind = KeyEventKind::Repeat;
    hold(&mut screen, &clock, KeyEvent { kind, ..del });
    screen.key(KeyCode::Enter);
    let sent = screen.sent();
    assert!(
        matches!(
            sent.as_slice(),
            [MatrixCmd::Manage(ManageCmd::Ban { reason: None, .. })]
        ),
        "{sent:?}"
    );
}

/// The Enter of `/help`, or of its row in the palette, closes the help only when it comes
/// again.
#[test]
fn an_enter_that_is_held_down_leaves_the_help_open() {
    for palette in [false, true] {
        for (platform, kind) in HELD {
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            if palette {
                screen.app.perform(Action::OpenPalette);
                for c in "This help".chars() {
                    screen.key(KeyCode::Char(c));
                }
            } else {
                screen.app.composer.set_text("/help");
            }
            screen.key(KeyCode::Enter);
            assert!(screen.app.help_open, "{}", screen.text());
            hold_enter(&mut screen, &clock, kind);
            assert!(
                screen.app.help_open,
                "palette: {palette}, {platform:?} {kind:?}"
            );
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            assert!(
                !screen.app.help_open,
                "palette: {palette}, {platform:?} {kind:?}"
            );
        }
    }
}

/// The Enter that opened one of them sends nothing while it stays down.
#[test]
fn an_enter_that_is_held_down_sends_no_sticker_and_no_vote() {
    for (window, open) in sending_windows() {
        for (platform, kind) in HELD {
            let clock = GivenClock::start();
            let mut screen = moderated_on(platform, (80, 24));
            open(&mut screen);
            screen.sent();
            hold_enter(&mut screen, &clock, kind);
            let sent = screen.sent();
            assert!(!acts(&sent), "{window}, {platform:?} {kind:?}: {sent:?}");
            assert!(
                screen.app.modal.is_some(),
                "{window}, {platform:?} {kind:?}"
            );
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            let sent = screen.sent();
            assert!(acts(&sent), "{window}, {platform:?} {kind:?}: {sent:?}");
        }
    }
}

/// A picture that Enter opened from the gallery stays open while it is down, and so does the
/// list when Enter closed the picture.
#[test]
fn an_enter_that_is_held_down_in_the_gallery_opens_one_picture() {
    for (platform, kind) in HELD {
        let clock = GivenClock::start();
        let mut screen = moderated_on(platform, (80, 24));
        screen.app.images = ImageStore::new(Graphics::halfblocks());
        let room = screen.app.active;
        let picture = crate::gallery::testing::with_picture("$1", 1_796_731_200_000);
        screen.app.rooms[room].messages = vec![picture];
        screen.app.perform(Action::OpenGallery);
        screen.draw();
        assert!(matches!(screen.app.modal, Some(Modal::Gallery(_))));
        clock.pass(GUARD);
        screen.key(KeyCode::Enter);
        assert!(screen.app.images.viewer_open(), "{}", screen.text());
        hold_enter(&mut screen, &clock, kind);
        assert!(screen.app.images.viewer_open(), "{platform:?} {kind:?}");
        clock.pass(GUARD);
        screen.key(KeyCode::Enter);
        assert!(matches!(screen.app.modal, Some(Modal::Gallery(_))));
        hold_enter(&mut screen, &clock, kind);
        assert!(!screen.app.images.viewer_open(), "{platform:?} {kind:?}");
    }
}

/// Before a large file is saved or opened the app asks for the same key again: held down, it
/// asks and does not answer, whichever key it is and wherever it was pressed.
#[test]
fn a_key_that_is_held_down_asks_about_a_large_file_and_saves_none() {
    let saves = |sent: &[MatrixCmd]| {
        let saves = |sent: &&MatrixCmd| matches!(sent, MatrixCmd::SaveFile { .. });
        sent.iter().filter(saves).count()
    };
    let in_chat: Open = |screen| {
        screen.app.focus = Pane::Timeline;
        screen.app.timeline.selected = Some(0);
        // (A key that types nothing asks as well.)
        let f5 = (KeyCode::F(5), KeyModifiers::NONE);
        let timeline = crate::keymap::Context::Timeline;
        let keys = &mut screen.app.keymap;
        keys.apply_rebind(timeline, Action::Save, f5.0, f5.1);
    };
    let in_gallery: Open = |screen| {
        screen.app.perform(Action::OpenGallery);
        let shown = screen.text();
        assert!(
            matches!(screen.app.modal, Some(Modal::Gallery(_))),
            "{shown}"
        );
    };
    for (place, open, code) in [
        ("chat", in_chat, KeyCode::Char('o')),
        ("chat", in_chat, KeyCode::F(5)),
        ("gallery", in_gallery, KeyCode::Char('s')),
        ("gallery", in_gallery, KeyCode::Enter),
    ] {
        for kind in [KeyEventKind::Repeat, KeyEventKind::Press] {
            let clock = GivenClock::start();
            let mut screen = moderated_on(Platform::Terminal, (80, 24));
            let room = screen.app.active;
            let film = crate::app::files::tests::file_message("film.bin", 3_000_000_000);
            screen.app.rooms[room].messages = vec![film];
            open(&mut screen);
            screen.draw();
            clock.pass(GUARD);
            screen.sent();
            screen.key(code);
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            hold(&mut screen, &clock, KeyEvent { kind, ..key });
            let sent = screen.sent();
            assert_eq!(saves(&sent), 0, "{place}, {code:?} {kind:?}: {sent:?}");
            clock.pass(GUARD);
            screen.key(code);
            let sent = screen.sent();
            assert_eq!(saves(&sent), 1, "{place}, {code:?} {kind:?}: {sent:?}");
        }
    }
}

/// Presses Ctrl-Q and holds it down for `long`, as `kind` says it.
fn hold_ctrl_q(app: &mut App, clock: &GivenClock, kind: KeyEventKind, long: Duration) {
    const REPEATS: Duration = Duration::from_millis(40);
    let quit = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
    app.on_event(InputEvent::Key(quit));
    clock.pass(Duration::from_millis(500));
    for _ in 0..long.as_millis() / REPEATS.as_millis() {
        app.on_event(InputEvent::Key(KeyEvent { kind, ..quit }));
        clock.pass(REPEATS);
    }
}

/// While something would be lost Ctrl-Q asks for another one, and holding it down is none:
/// neither right after it asked, nor once that is too long ago to be an answer. So it is in a
/// window, with `lost` there, and in the chat.
pub(in crate::app) fn ctrl_q_that_is_held_down_does_not_quit(lost: impl Fn() -> App) {
    let quit = InputEvent::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
    for kind in [KeyEventKind::Repeat, KeyEventKind::Press] {
        for seconds in [2, 12] {
            let clock = GivenClock::start();
            let mut app = lost();
            hold_ctrl_q(&mut app, &clock, kind, Duration::from_secs(seconds));
            assert!(!app.should_quit(), "{kind:?}, {seconds} s");
        }
        let clock = GivenClock::start();
        let mut app = lost();
        hold_ctrl_q(&mut app, &clock, kind, Duration::from_secs(2));
        clock.pass(GUARD);
        app.on_event(quit.clone());
        assert!(app.should_quit(), "{kind:?}: pressed again");
    }
}

/// What takes a saved message off the list may be any key.
#[test]
fn any_key_that_is_held_down_takes_no_reminder_away() {
    for code in [KeyCode::F(5), KeyCode::Backspace, KeyCode::Enter] {
        let clock = GivenClock::start();
        let mut screen = Screen::on(Platform::Terminal, (80, 24));
        screen.app.focus = Pane::Timeline;
        let timeline = crate::keymap::Context::Timeline;
        let keys = &mut screen.app.keymap;
        keys.apply_rebind(timeline, Action::SaveForLater, code, KeyModifiers::NONE);
        let room = screen.app.active;
        screen.app.rooms[room].messages[0].item = Some(ItemRef::Event("$1:example.org".into()));
        screen.app.timeline.selected = Some(0);
        screen.key(code);
        let item = screen.app.bookmarks.store.items()[0].clone();
        let tomorrow = screen.app.bookmarks.clock.now_secs() + 86_400;
        let store = &mut screen.app.bookmarks.store;
        store.set_reminder(&item.room_id, &item.event_id, Some(tomorrow));
        screen.key(code);
        let kind = KeyEventKind::Repeat;
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        hold(&mut screen, &clock, KeyEvent { kind, ..key });
        // (Taken off and saved again, it would be there without the reminder.)
        let kept = screen.app.bookmarks.store.items();
        assert_eq!(kept.len(), 1, "{code:?}");
        assert_eq!(kept[0].remind_at, Some(tomorrow), "{code:?}");
        screen.key(code);
        assert_eq!(screen.app.bookmarks.store.items().len(), 0, "{code:?}");
    }
}

/// The field for a new address stands above the list, and Del there is for its text, whatever
/// the list asks.
#[test]
fn del_that_is_held_down_in_the_address_field_deletes_on() {
    let mut screen = Screen::open((80, 24), "extra: room info addresses populated", |app| {
        let Some(Modal::RoomInfo(info)) = &mut app.modal else {
            panic!("room info");
        };
        let Some(SettingSubview::Addresses { input, focus, .. }) = info.on_top.page_mut() else {
            panic!("addresses");
        };
        input.set("cats");
        *focus = 0;
        app.set_window_asks(Some(About::Address("#local:example.org".into())));
    });
    screen.key(KeyCode::Home);
    let del = KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE);
    let kind = KeyEventKind::Repeat;
    for _ in 0..2 {
        screen
            .app
            .on_event(InputEvent::Key(KeyEvent { kind, ..del }));
    }
    let Some(Modal::RoomInfo(info)) = &screen.app.modal else {
        panic!("room info");
    };
    let Some(SettingSubview::Addresses { input, .. }) = info.on_top.page() else {
        panic!("addresses");
    };
    assert_eq!(input.as_str(), "ts");
}

/// A window with a page on which Enter shows another one, and what is ready for that.
type Page = (&'static str, &'static str, Open);

const PAGES: [Page; 10] = [
    ("listing question", "extra: room info populated", |screen| {
        at_setting(screen, RoomSetting::Directory);
    }),
    ("upgrade", "extra: room info populated", |screen| {
        at_setting(screen, RoomSetting::Upgrade);
    }),
    ("join rule", "extra: room info populated", |screen| {
        at_setting(screen, RoomSetting::JoinRule);
    }),
    ("encryption", "extra: room info populated", |screen| {
        at_setting(screen, RoomSetting::Encryption);
    }),
    ("set up recovery", "keys status", |screen| {
        screen.app.on_matrix(MatrixEvent::Security(Security {
            device: DeviceTrust::Verified,
            identity: Identity::Present,
            signing_keys: true,
            master_key: true,
            recovery: RecoveryStatus::NotSetUp,
            ..Security::default()
        }));
        at_button(screen, 0);
    }),
    ("export keys", "keys status", |screen| at_button(screen, 2)),
    ("import keys", "keys status", |screen| at_button(screen, 3)),
    ("next key", "keybinds browse", |_| ()),
    ("from the join rule", "extra: room info join rule", |_| ()),
    ("from the reminder", "saved list", |screen| {
        let room = screen.app.active;
        let message = &mut screen.app.rooms[room].messages[0];
        message.item = Some(ItemRef::Event("$1:example.org".into()));
        let list = screen.app.modal.take();
        screen.app.focus = Pane::Timeline;
        screen.app.timeline.selected = Some(0);
        screen.app.perform(Action::SaveForLater);
        assert_eq!(screen.app.bookmarks.store.items().len(), 1);
        screen.app.modal = list;
        screen.key(KeyCode::Char('r'));
    }),
];

/// This button of the page "Encryption keys" has the focus.
fn at_button(screen: &mut Screen, button: usize) {
    let Some(Modal::Keys(popup)) = &mut screen.app.modal else {
        panic!("{}", screen.text());
    };
    popup.focus = Some(button);
}

/// A page that takes the place of another in the same window is as good as a window of its own:
/// the Enter that led there does nothing on it while it is down, and the next one does.
#[test]
fn an_enter_that_is_held_down_does_nothing_on_the_page_it_led_to() {
    for (page, window, ready) in PAGES {
        for (platform, kind) in HELD {
            let case = format!("{page}, {platform:?} {kind:?}");
            let clock = GivenClock::start();
            let mut screen = Screen::on(platform, (80, 24)).with(window, |_| ());
            ready(&mut screen);
            screen.draw();
            clock.pass(GUARD);
            let before = screen.app.window_open();
            screen.key(KeyCode::Enter);
            screen.sent();
            let led_to = screen.shown();
            if window == "keys status" && page.ends_with("keys") && !platform.has_key_files() {
                let why = "Not available in the browser";
                assert!(led_to.0.contains(why), "{case}\n{}", led_to.0);
                continue;
            }
            let other_page = screen
                .app
                .window_open()
                .is_some_and(|now| Some(now) != before);
            assert!(other_page, "{case}: no page\n{}", led_to.0);
            // Looked at after each: a question that every other one puts away is back at the end.
            clock.pass(Duration::from_millis(500));
            let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
            for press in 1..=20 {
                let held = KeyEvent { kind, ..enter };
                screen.app.on_event(InputEvent::Key(held));
                screen.draw();
                let sent = screen.sent();
                assert!(sent.is_empty(), "{case}, {press}: {sent:?}");
                assert_eq!(screen.shown(), led_to, "{case}, {press}");
                clock.pass(Duration::from_millis(40));
            }
            clock.pass(GUARD);
            screen.key(KeyCode::Enter);
            let goes_on = screen.shown() != led_to || !screen.sent().is_empty();
            assert!(
                goes_on,
                "{case}: nothing came of the next one\n{}",
                led_to.0
            );
        }
    }
}
