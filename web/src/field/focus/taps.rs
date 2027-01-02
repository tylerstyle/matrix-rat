//! What taps do to a phone's keyboard, with the app itself: every case that leads into the message
//! box, leaves the user there, or leads elsewhere.

use std::cell::RefCell;

use matrix_rat_engine::engine::{
    App, BarKey, ColorScheme, Config, InputEvent, KeyCode, KeyEvent, KeyModifiers, MatrixEvent,
    MouseButton, MouseEvent, MouseEventKind, NothingHere, Picked, Platform, ShellCommand, Source,
    Touch, draw,
};
use ratzilla::ratatui::{Terminal, backend::TestBackend};

use super::{FieldFocusPlan, GestureFocus, field_focus_plan, field_left, field_synced};
use crate::field::tests::down;
use crate::field::{FieldTarget, HardwareKeyboard, route_field_key};
use crate::keybar::ModifierLatch;
use crate::keys::KeyDown;
use crate::storage::{BrowserStorage, MemoryStore};
use crate::viewport::KeyboardState;

/// A phone with the demo, whose text field gets the focus and loses it as the page's does.
struct Phone {
    app: App,
    terminal: Terminal<TestBackend>,
    target: Option<FieldTarget>,
    /// The field has the focus, and with it the keyboard is there: the phone's own, or a real one.
    keyboard: bool,
    /// The phone's own keyboard. Nothing opens it while a real one is docked.
    own: KeyboardState,
    docked: bool,
    judge: HardwareKeyboard,
}

impl Phone {
    /// With a room of the demo open, and the keyboard closed.
    fn in_room(name: &str) -> Self {
        let storage = Box::new(BrowserStorage::new(MemoryStore::default()));
        let config = Config::parse("record_voice = true").unwrap();
        let probes = Box::new(NothingHere);
        let mut app = App::new_in_scheme(&config, storage, probes, None, ColorScheme::Dark);
        app.set_platform(Platform::Browser);
        app.set_coarse_pointer(true);
        app.set_key_bar(true);
        app.set_voice_recording_supported(true);
        app.add_demo_space();
        let mut phone = Self {
            app,
            terminal: Terminal::new(TestBackend::new(41, 44)).unwrap(),
            target: None,
            keyboard: false,
            own: KeyboardState::default(),
            docked: false,
            judge: HardwareKeyboard::default(),
        };
        phone.follow(GestureFocus::None);
        phone.tap("‹ Rooms");
        phone.tap(name);
        assert!(!phone.keyboard, "a room is opened to be read");
        phone
    }

    /// The same, with the keyboard open in the message box.
    fn writing_in(name: &str) -> Self {
        let mut phone = Self::in_room(name);
        phone.tap_box();
        assert!(
            phone.keyboard,
            "a tap into the message box opens the keyboard"
        );
        phone
    }

    /// What the shell does after each event, and what the field's own focus does then.
    fn follow(&mut self, gesture: GestureFocus) {
        let after = self.app.text_focus().as_ref().map(FieldTarget::from);
        let real = self.judge.in_use();
        let wanted = if real && self.keyboard {
            after.map(FieldTarget::at_real_keyboard)
        } else {
            after
        };
        let plan = field_focus_plan(self.target, wanted, gesture, self.keyboard);
        self.target = after;
        self.keyboard = plan.ends_focused();
        field_synced(&mut self.app, self.keyboard, real);
        let given = plan == FieldFocusPlan::Focus && !self.docked;
        self.own_is(self.keyboard && (given || self.own.open));
        if plan == FieldFocusPlan::Focus {
            self.app
                .on_event(InputEvent::Shell(ShellCommand::FocusText));
            self.follow(GestureFocus::None);
        }
        let app = &mut self.app;
        self.terminal.draw(|frame| draw(frame, app)).unwrap();
    }

    fn own_is(&mut self, open: bool) {
        self.own.openings += u32::from(open && !self.own.open);
        self.own.open = open;
        self.judge.follow(self.own);
    }

    /// A letter in the field, of whatever keyboard there is: an iPhone's own sends it as a real
    /// one does.
    fn letter(&mut self) {
        assert!(self.keyboard);
        let key = KeyDown {
            key_code: 65,
            ..down("a", "KeyA")
        };
        let (latch, kind) = (&mut ModifierLatch::default(), self.target.unwrap().kind);
        route_field_key(&key, latch, kind, false, true, false, &mut self.judge);
    }

    fn dock(&mut self) {
        self.docked = true;
        self.own_is(false);
    }

    /// The Back of Android closes its keyboard, and the field does not lose the focus.
    fn back(&mut self) {
        assert!(self.keyboard && self.own.open);
        self.own_is(false);
    }

    fn screen(&self) -> String {
        format!("{}", self.terminal.backend())
    }

    /// The first cell of `words`, from the bottom of the screen if `last`.
    fn find(&self, words: &str, last: bool) -> (u16, u16) {
        let buffer = self.terminal.backend().buffer();
        let area = buffer.area;
        let mut found = (0..area.height).flat_map(|y| (0..area.width).map(move |x| (x, y)));
        let is_here = |&(x, y): &(u16, u16)| {
            let rest = (x..area.width).map(|x| buffer[(x, y)].symbol());
            rest.collect::<String>().starts_with(words)
        };
        let found = if last {
            found.rfind(is_here)
        } else {
            found.find(is_here)
        };
        found.unwrap_or_else(|| panic!("{words:?} is not on the screen:\n{}", self.screen()))
    }

    fn touch(&mut self, cell: (u16, u16), button: MouseButton) {
        let touch = self.app.touched_at(cell.0, cell.1);
        self.lift(cell, touch, button);
    }

    /// The finger leaves that had come down as `touch`.
    fn lift(&mut self, (column, row): (u16, u16), touch: Touch, button: MouseButton) {
        let gesture = match button {
            MouseButton::Left => GestureFocus::of_tap(&self.app, (column, row), Some(&touch)),
            MouseButton::Right | MouseButton::Middle => GestureFocus::None,
        };
        let mouse = |kind| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let down = mouse(MouseEventKind::Down(button));
        self.app.on_touch(down, Some(touch));
        self.follow(gesture);
        let up = mouse(MouseEventKind::Up(button));
        self.app.on_event(InputEvent::Mouse(up));
        self.follow(GestureFocus::None);
    }

    fn tap(&mut self, words: &str) {
        self.touch(self.find(words, false), MouseButton::Left);
    }

    /// Of several, the one nearest to the message box.
    fn tap_last(&mut self, words: &str) {
        self.touch(self.find(words, true), MouseButton::Left);
    }

    fn tap_box(&mut self) {
        let (column, row) = self.find("╭ 3 ", true);
        self.touch((column + 4, row + 1), MouseButton::Left);
    }

    fn resize(&mut self, width: u16, height: u16) {
        self.terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        self.follow(GestureFocus::None);
    }

    fn scroll_up(&mut self) {
        self.app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }));
        self.follow(GestureFocus::None);
    }

    fn long_press(&mut self, words: &str) {
        self.touch(self.find(words, false), MouseButton::Right);
    }

    /// A key of the key bar.
    fn press(&mut self, key: BarKey) {
        let event = self.app.press_bar_key(key);
        self.app.on_event(event.expect("the key does something"));
        self.follow(GestureFocus::KeyOrBar);
    }

    /// `Go` of the phone's own keyboard.
    fn go(&mut self) {
        assert!(self.keyboard);
        self.app.on_event(InputEvent::Shell(ShellCommand::Submit));
        self.follow(GestureFocus::Preserve);
    }

    /// The phone's own key that puts its keyboard away. The next tap comes before anything else.
    fn put_away(&mut self) {
        self.keyboard = false;
        self.own_is(false);
        field_left(&mut self.app);
    }

    /// With the palette open, and what there is for `words`.
    fn look_up(&mut self, words: &str) {
        self.press(BarKey::Palette);
        assert!(self.keyboard, "the palette is there to type in");
        self.type_in(words);
    }

    fn shows(&self, words: &str) -> bool {
        self.screen().contains(words)
    }

    fn attach(&mut self) {
        self.app.on_files(vec![Picked::Read(Source::Bytes {
            name: "a.txt".to_owned(),
            mime: String::new(),
            data: b"notes".as_slice().into(),
            video: None,
            small: None,
        })]);
        self.follow(GestureFocus::None);
        assert!(self.shows("a.txt"), "{}", self.screen());
    }

    fn type_in(&mut self, text: &str) {
        self.app.on_event(InputEvent::Edit {
            text: text.to_owned(),
            cursor: text.len(),
        });
        self.follow(GestureFocus::None);
    }
}

/// What a test does with the phone.
type Step = fn(&mut Phone);

const OWN: &str = "Good to know";
const OTHERS: &str = "Morning! Is";

#[test]
fn what_is_begun_by_a_tap_to_be_written_opens_the_keyboard() {
    for (message, entry, begun) in [
        (OWN, "Edit", "Editing"),
        (OWN, "Reply ", "Replying"),
        (OTHERS, "Reply ", "Replying"),
        (OTHERS, "Reply in thread", "Thread"),
    ] {
        for keyboard in [false, true] {
            let mut phone = Phone::in_room("rust");
            if keyboard {
                phone.tap_box();
            }
            phone.long_press(message);
            assert!(!phone.keyboard, "the menu has the place for itself");
            phone.tap(entry);
            assert!(phone.shows(begun), "{entry}:\n{}", phone.screen());
            assert!(
                phone.keyboard,
                "{entry}, the keyboard open before: {keyboard}"
            );
        }
    }
}

/// With the key bar, and out of the palette, whose own field has the keyboard.
#[test]
fn what_is_begun_by_a_key_to_be_written_opens_the_keyboard() {
    let begin: [(&str, Step); 4] = [
        ("Replying", |phone| {
            phone.long_press(OTHERS);
            phone.press(BarKey::Enter);
        }),
        ("Editing", |phone| {
            phone.look_up("edit your last");
            phone.press(BarKey::Enter);
        }),
        ("/notice", |phone| {
            phone.look_up("send a notice");
            phone.go();
        }),
        ("/notice", |phone| {
            phone.look_up("send a notice");
            phone.tap_last("Send a notice");
        }),
    ];
    for (begun, begin) in begin {
        for keyboard in [false, true] {
            let mut phone = Phone::in_room("rust");
            if keyboard {
                phone.tap_box();
            }
            begin(&mut phone);
            assert!(phone.shows(begun), "{}", phone.screen());
            assert!(phone.keyboard, "{begun}, before: {keyboard}");
        }
    }
}

#[test]
fn what_leaves_the_user_in_the_message_box_leaves_the_keyboard_as_it_is() {
    let cases: [(&str, Step, Step); 6] = [
        (
            "the cross of a file",
            |phone| phone.attach(),
            |phone| {
                phone.tap_last("✕");
                assert!(!phone.shows("a.txt"), "{}", phone.screen());
            },
        ),
        (
            "the cross of an answer",
            |phone| {
                phone.long_press(OTHERS);
                phone.tap("Reply ");
                assert!(phone.shows("Replying"));
            },
            |phone| {
                phone.tap_last("✕");
                assert!(!phone.shows("Replying"), "{}", phone.screen());
            },
        ),
        (
            "the cross of a change",
            |phone| {
                phone.long_press(OWN);
                phone.tap("Edit");
                assert!(phone.shows("Editing"));
            },
            |phone| {
                phone.tap_last("✕");
                assert!(!phone.shows("Editing"), "{}", phone.screen());
            },
        ),
        ("a reaction", |_| {}, |phone| phone.tap("👍")),
        (
            "the way to the newest message",
            |phone| {
                phone.resize(41, 20);
                phone.scroll_up();
                assert!(phone.shows("newest"), "{}", phone.screen());
            },
            |phone| {
                phone.tap("↓ newest");
                assert!(!phone.shows("newest"), "{}", phone.screen());
            },
        ),
        (
            "a completion",
            |phone| phone.type_in("@car"),
            |phone| {
                phone.tap_last("carol");
                assert!(!phone.shows("@car "), "{}", phone.screen());
            },
        ),
    ];
    for (what, before, tap) in cases {
        for keyboard in [false, true] {
            let mut phone = Phone::in_room("rust");
            before(&mut phone);
            if keyboard {
                phone.tap_box();
            } else {
                phone.put_away();
            }
            tap(&mut phone);
            assert_eq!(phone.keyboard, keyboard, "{what}");
        }
    }
}

#[test]
fn what_leads_out_of_the_message_box_closes_the_keyboard_and_opens_none() {
    let cases: [(&str, Step); 16] = [
        ("a message", |phone| phone.tap(OTHERS)),
        ("the room list", |phone| phone.tap("‹ Rooms")),
        ("nothing", |phone| {
            // (Between the key bar and the message box.)
            let (column, row) = phone.find("3 Message", true);
            phone.touch((column, row - 1), MouseButton::Left);
        }),
        ("a message's menu", |phone| phone.long_press(OTHERS)),
        ("a menu that is closed again", |phone| {
            phone.long_press(OTHERS);
            phone.tap("3 Message");
            assert!(!phone.shows("Reply "), "{}", phone.screen());
        }),
        ("a room", |phone| {
            phone.tap("‹ Rooms");
            phone.tap("design");
        }),
        ("the room that mentions the user", |phone| {
            phone.tap("@1");
            assert!(phone.shows("#design"), "{}", phone.screen());
        }),
        ("the microphone", |phone| phone.tap("🎤")),
        ("the key for the microphone", |phone| {
            phone.press(BarKey::Record);
        }),
        ("the paper clip", |phone| phone.tap("📎")),
        ("the emoji window", |phone| phone.tap("🙂")),
        ("an emoji out of it", |phone| {
            phone.tap("🙂");
            let rev = phone.app.browser_emoji_state().unwrap().rev;
            phone.app.emoji_pick_at(0, rev, false);
            phone.follow(GestureFocus::None);
            assert!(!phone.app.composer_text().is_empty());
        }),
        ("the box's own menu", |phone| {
            let (column, row) = phone.find("3 Message", true);
            phone.touch((column + 2, row + 1), MouseButton::Right);
            phone.tap("Paste");
        }),
        ("the key up to the messages", |phone| {
            phone.press(BarKey::Up);
        }),
        // (Windows with nothing to type in, and the way back from there.)
        ("the settings", |phone| {
            phone.look_up("settings");
            phone.go();
            assert!(!phone.keyboard && phone.shows("Settings"));
            phone.press(BarKey::Esc);
        }),
        ("the help", |phone| {
            phone.look_up("this help");
            phone.tap_last("This help");
            assert!(!phone.keyboard && !phone.shows("Command palette"));
            phone.press(BarKey::Esc);
        }),
    ];
    for (what, tap) in cases {
        let mut closed = Phone::in_room("rust");
        tap(&mut closed);
        assert!(!closed.keyboard, "{what}, with the keyboard closed");
        let mut open = Phone::writing_in("rust");
        tap(&mut open);
        assert!(!open.keyboard, "{what}, with the keyboard open");
    }
    // A thread that has answers already, and the way back out of it.
    let mut phone = Phone::writing_in("matrix-rat");
    phone.tap("Welcome to the demo");
    phone.long_press("Welcome to the demo");
    phone.tap("Open thread");
    assert!(phone.shows("Threads work too"), "{}", phone.screen());
    assert!(!phone.keyboard, "a thread is opened to be read");
}

/// The message box has the keys before and after.
#[test]
fn a_tap_on_a_room_that_is_shown_with_the_chat_closes_the_keyboard_also_on_the_open_one() {
    // In the row of rooms above the chat.
    let mut phone = Phone::writing_in("rust");
    phone.tap("D ⁵");
    assert!(phone.shows("#design"), "{}", phone.screen());
    assert!(!phone.keyboard);
    // In the list beside it, on a tablet.
    for (room, title) in [(" design", "#design"), (" rust", "#rust")] {
        let mut tablet = Phone::in_room("rust");
        tablet.resize(100, 30);
        tablet.tap_box();
        assert!(tablet.keyboard);
        tablet.tap(room);
        assert!(tablet.shows(title), "{}", tablet.screen());
        assert!(!tablet.keyboard, "{title}");
    }
}

/// The ways to close a window again.
const CLOSE: [(&str, Step); 3] = [
    ("Esc", |phone| phone.press(BarKey::Esc)),
    ("its own esc", |phone| phone.tap("Esc")),
    ("a tap beside it", |phone| {
        phone.touch((0, 0), MouseButton::Left);
    }),
];

/// The phone closes its keyboard by itself, too: with a key of its own. The box still has the keys
/// then, and a window over it that is closed leaves them there.
#[test]
fn a_keyboard_that_was_put_away_does_not_come_back_as_a_window_closes() {
    let mut phone = Phone::writing_in("rust");
    phone.put_away();
    phone.long_press(OTHERS);
    assert!(phone.shows("Reply "), "{}", phone.screen());
    phone.tap("3 Message");
    assert!(!phone.shows("Reply "), "{}", phone.screen());
    assert!(!phone.keyboard);

    let mut wrong = Vec::new();
    for in_the_window in [false, true] {
        for (how, close) in CLOSE {
            let mut phone = Phone::writing_in("rust");
            if !in_the_window {
                phone.put_away();
            }
            phone.press(BarKey::Palette);
            assert!(phone.keyboard && phone.shows("Command palette"));
            if in_the_window {
                phone.put_away();
            }
            close(&mut phone);
            assert!(!phone.shows("Command palette"), "{}", phone.screen());
            if phone.keyboard {
                wrong.push(format!("{how}, put away in it: {in_the_window}"));
            }
        }
    }
    assert!(wrong.is_empty(), "it is back: {wrong:#?}");
}

#[test]
fn a_window_that_is_closed_again_leaves_the_keyboard_as_it_was_before() {
    let windows: [(&str, Step); 3] = [
        ("Command palette", |phone| {
            phone.press(BarKey::Palette);
            // On nothing in the window, which says nothing about what is below it.
            phone.tap("Command palette");
        }),
        (" Find ", |phone| {
            phone.look_up("find in this room");
            phone.go();
        }),
        ("Start a poll", |phone| {
            phone.look_up("start a poll");
            phone.press(BarKey::Enter);
        }),
    ];
    let mut wrong = Vec::new();
    for (title, open) in windows {
        for (how, close) in CLOSE {
            for keyboard in [false, true] {
                let mut phone = Phone::in_room("rust");
                if keyboard {
                    phone.tap_box();
                }
                open(&mut phone);
                assert!(phone.shows(title), "{}", phone.screen());
                assert!(phone.keyboard, "{title}");
                close(&mut phone);
                assert!(!phone.shows(title), "{}", phone.screen());
                if phone.keyboard != keyboard {
                    wrong.push(format!("{title}, {how}, before: {keyboard}"));
                }
            }
        }
    }
    // A command that has nothing to do with the message box is no more than that.
    let run: [(&str, Step); 3] = [
        ("Go", Phone::go),
        ("↵", |phone| phone.press(BarKey::Enter)),
        ("a tap", |phone| phone.tap_last("Next theme")),
    ];
    for (how, run) in run {
        for keyboard in [false, true] {
            let mut phone = Phone::in_room("rust");
            if keyboard {
                phone.tap_box();
            }
            phone.look_up("next theme");
            run(&mut phone);
            assert!(!phone.shows("Command palette"), "{}", phone.screen());
            if phone.keyboard != keyboard {
                wrong.push(format!("a command by {how}, before: {keyboard}"));
            }
        }
    }
    assert!(wrong.is_empty(), "not as before: {wrong:#?}");
}

/// A window has come over the message that the finger came down on: the tap is for nothing there, and
/// what is written in that window goes on.
#[test]
fn a_tap_that_is_for_nothing_any_more_leaves_the_keyboard_as_it_is() {
    for keyboard in [false, true] {
        let mut phone = Phone::in_room("rust");
        let at = phone.find(OTHERS, false);
        let touch = phone.app.touched_at(at.0, at.1);
        phone.look_up("start a poll");
        phone.press(BarKey::Enter);
        if !keyboard {
            phone.put_away();
            phone.follow(GestureFocus::None);
        }
        assert!(phone.shows("Start a poll"), "{}", phone.screen());
        let before = phone.screen();
        phone.lift(at, touch, MouseButton::Left);
        assert_eq!(phone.keyboard, keyboard);
        assert_eq!(phone.screen(), before);
        // (One that is for the window, and not for its fields, closes it.)
        phone.tap("Start a poll");
        assert!(!phone.keyboard);
    }
}

/// Somebody is ignored no more as the user looks for another one in that list, and the tap is refused:
/// they are told so, and go on with what they type.
#[test]
fn a_tap_on_a_list_that_has_just_changed_leaves_the_keyboard_as_it_is() {
    const CAROL: &str = "@carol:example.org";
    const DAVE: &str = "@dave:example.org";
    let ignored = |people: &[&str]| {
        let people = people.iter().map(|user| (*user).to_owned());
        MatrixEvent::IgnoredUsers(people.collect())
    };
    for keyboard in [false, true] {
        let mut phone = Phone::in_room("rust");
        phone.app.on_matrix(ignored(&[CAROL, DAVE]));
        phone.look_up("settings");
        phone.go();
        let end = KeyEvent::new(KeyCode::End, KeyModifiers::NONE);
        phone.app.on_event(InputEvent::Key(end));
        phone.follow(GestureFocus::KeyOrBar);
        phone.tap_last("Ignored users");
        if keyboard {
            phone.tap("Filter");
        }
        assert_eq!(phone.keyboard, keyboard, "{}", phone.screen());

        let at = phone.find(CAROL, false);
        phone.app.on_matrix(ignored(&[DAVE]));
        phone.touch(at, MouseButton::Left);
        assert!(phone.shows("just changed"), "{}", phone.screen());
        assert_eq!(phone.keyboard, keyboard);
    }
}

/// The app is at something else for a moment, and cannot say what a tap is for.
#[test]
fn a_tap_that_the_app_cannot_be_asked_about_leaves_the_keyboard_as_it_is() {
    let app = RefCell::new(Phone::in_room("rust").app);
    let closes = GestureFocus::GridTap {
        tapped_text_hit: false,
    };
    assert_eq!(GestureFocus::asked_of(&app, |_| closes), closes);
    let busy = app.borrow_mut();
    let asked = GestureFocus::asked_of(&app, |_| closes);
    drop(busy);
    assert_eq!(asked, GestureFocus::Preserve);
}

#[test]
fn a_room_that_was_looked_up_is_opened_to_be_read() {
    let look: [(&str, Step); 2] = [
        ("the palette", |phone| phone.look_up("design")),
        ("the room list", |phone| {
            phone.tap("‹ Rooms");
            phone.tap("type to filter");
            assert!(phone.keyboard, "{}", phone.screen());
            phone.type_in("design");
        }),
    ];
    let open: [(&str, Step); 3] = [
        ("Go", Phone::go),
        ("↵", |phone| phone.press(BarKey::Enter)),
        ("a tap", |phone| phone.tap_last(" design")),
    ];
    let mut wrong = Vec::new();
    for (place, look) in look {
        for (how, open) in open {
            for keyboard in [false, true] {
                let mut phone = Phone::in_room("rust");
                if keyboard {
                    phone.tap_box();
                }
                look(&mut phone);
                open(&mut phone);
                assert!(phone.shows("#design"), "{}", phone.screen());
                assert!(phone.shows("New palette is up"), "{}", phone.screen());
                if phone.keyboard {
                    wrong.push(format!("{place}, {how}, before: {keyboard}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "the keyboard is there: {wrong:#?}");
}

#[test]
fn a_thread_is_left_to_read_by_the_key_as_by_the_arrow() {
    let leave: [(&str, Step); 2] = [
        ("Esc", |phone| phone.press(BarKey::Esc)),
        ("the arrow", |phone| phone.tap("← back")),
    ];
    for (how, leave) in leave {
        let mut phone = Phone::in_room("matrix-rat");
        // (The line under the message: the keys stay in the message box, there and after it.)
        phone.tap("2 replies");
        assert!(phone.shows("Threads work too"), "{}", phone.screen());
        assert!(!phone.keyboard, "a thread is opened to be read");
        phone.tap_box();
        assert!(phone.keyboard);
        leave(&mut phone);
        assert!(!phone.shows("Threads work too"), "{}", phone.screen());
        assert!(phone.shows("Welcome to the demo"), "{}", phone.screen());
        assert!(!phone.keyboard, "{how}");
    }
}

/// What a key of the phone does in the message box, while it stays there.
#[test]
fn what_is_sent_leaves_the_keyboard_open() {
    let send: [(&str, Step); 3] = [
        ("Go", Phone::go),
        ("➤", |phone| phone.tap_last("➤")),
        ("↵", |phone| phone.press(BarKey::Enter)),
    ];
    for (how, send) in send {
        let mut phone = Phone::writing_in("rust");
        phone.type_in("On my way");
        send(&mut phone);
        assert!(phone.shows("On my way"), "{}", phone.screen());
        assert!(phone.keyboard, "{how}");
    }
}

/// Without the focus there is no accent of a dead key. Nobody writes in an opened room for all that.
#[test]
fn at_a_real_keyboard_the_message_box_keeps_the_focus() {
    let go: [(&str, Step); 5] = [
        ("a room of the palette by Enter", |phone| {
            phone.look_up("design");
            phone.press(BarKey::Enter);
        }),
        ("a room of the palette by a tap", |phone| {
            phone.look_up("design");
            phone.tap_last(" design");
        }),
        ("a room of the row", |phone| phone.tap("D ⁵")),
        ("the next room", |phone| {
            assert!(phone.app.press_bar_key(BarKey::Ctrl).is_none());
            phone.press(BarKey::Down);
        }),
        ("the palette, closed again", |phone| {
            phone.press(BarKey::Palette);
            phone.press(BarKey::Esc);
        }),
    ];
    let mut wrong = Vec::new();
    for (how, go) in go {
        let mut phone = Phone::in_room("rust");
        phone.dock();
        phone.tap_box();
        phone.letter();
        go(&mut phone);
        assert!(!phone.shows("Command palette"), "{}", phone.screen());
        let writes = phone.app.text_focus().unwrap().auto_focus();
        if !phone.keyboard || phone.own.open || writes != phone.shows("#rust") {
            wrong.push(how);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    // Also where nothing was typed but in the palette.
    let mut phone = Phone::in_room("rust");
    phone.dock();
    phone.press(BarKey::Palette);
    phone.letter();
    phone.type_in("design");
    phone.press(BarKey::Enter);
    assert!(phone.shows("#design") && phone.keyboard);
    // The messages have the keys: the box has the focus no more.
    phone.tap("New palette is up");
    assert!(!phone.keyboard);
}

#[test]
fn without_the_real_keyboard_it_goes_by_the_phones_own_again() {
    let mut phone = Phone::in_room("rust");
    phone.dock();
    phone.tap_box();
    phone.letter();
    phone.look_up("design");
    phone.press(BarKey::Enter);
    assert!(phone.keyboard && !phone.own.open);
    phone.docked = false;
    // Nobody was writing in that room: a window over it leaves nothing behind.
    phone.press(BarKey::Palette);
    assert!(phone.own.open);
    phone.press(BarKey::Esc);
    assert!(!phone.keyboard && !phone.own.open);
    // And where somebody writes, a room closes it.
    phone.tap_box();
    assert!(phone.own.open);
    phone.look_up("nixos");
    phone.press(BarKey::Enter);
    assert!(phone.shows("#nixos"), "{}", phone.screen());
    assert!(!phone.keyboard && !phone.own.open);
}

/// The letters came while it was open, and its focus is still there: nothing may bring it back.
#[test]
fn after_the_back_of_android_nothing_counts_as_a_real_keyboard() {
    // What leaves the user in the message box.
    let mut phone = Phone::in_room("rust");
    phone.attach();
    phone.tap_box();
    phone.letter();
    phone.back();
    phone.tap_last("✕");
    assert!(!phone.shows("a.txt"), "{}", phone.screen());
    assert!(phone.keyboard && !phone.own.open);
    // What leads elsewhere, from the box and from the palette's own field.
    phone.tap("D ⁵");
    assert!(phone.shows("#design"), "{}", phone.screen());
    assert!(!phone.keyboard && !phone.own.open);
    let open: [Step; 2] = [
        |phone| phone.press(BarKey::Enter),
        |phone| phone.tap_last(" nixos"),
    ];
    for open in open {
        let mut phone = Phone::writing_in("rust");
        phone.look_up("nixos");
        phone.letter();
        phone.back();
        open(&mut phone);
        assert!(phone.shows("#nixos"), "{}", phone.screen());
        assert!(!phone.keyboard && !phone.own.open);
    }
}
