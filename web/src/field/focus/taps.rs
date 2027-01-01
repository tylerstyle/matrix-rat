//! What taps do to a phone's keyboard, with the app itself: every case that leads into the message
//! box, leaves the user there, or leads elsewhere.

use matrix_rat_engine::engine::{
    App, ColorScheme, Config, InputEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    NothingHere, Picked, Platform, ShellCommand, Source, draw,
};
use ratzilla::ratatui::{Terminal, backend::TestBackend};

use super::{FieldFocusPlan, GestureFocus, field_focus_plan};
use crate::field::FieldTarget;
use crate::storage::{BrowserStorage, MemoryStore};

/// A phone with the demo, whose text field gets the focus and loses it as the page's does.
struct Phone {
    app: App,
    terminal: Terminal<TestBackend>,
    target: Option<FieldTarget>,
    keyboard: bool,
}

impl Phone {
    /// With a room of the demo open, and the keyboard closed.
    fn in_room(name: &str) -> Self {
        let storage = Box::new(BrowserStorage::new(MemoryStore::default()));
        let config = Config::parse("").unwrap();
        let probes = Box::new(NothingHere);
        let mut app = App::new_in_scheme(&config, storage, probes, None, ColorScheme::Dark);
        app.set_platform(Platform::Browser);
        app.set_coarse_pointer(true);
        app.set_key_bar(true);
        app.add_demo_space();
        let mut phone = Self {
            app,
            terminal: Terminal::new(TestBackend::new(41, 44)).unwrap(),
            target: None,
            keyboard: false,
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
        let plan = field_focus_plan(self.target, after, gesture, self.keyboard);
        self.target = after;
        self.keyboard = plan.ends_focused();
        self.app.on_field_focus(self.keyboard);
        if plan == FieldFocusPlan::Focus {
            self.app
                .on_event(InputEvent::Shell(ShellCommand::FocusText));
            self.follow(GestureFocus::None);
        }
        let app = &mut self.app;
        self.terminal.draw(|frame| draw(frame, app)).unwrap();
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

    fn touch(&mut self, (column, row): (u16, u16), button: MouseButton) {
        let touched = self.app.touched_at(column, row);
        let gesture = match button {
            MouseButton::Left => GestureFocus::GridTap {
                tapped_text_hit: !touched.is_room() && self.app.is_text_hit(column, row),
            },
            MouseButton::Right | MouseButton::Middle => GestureFocus::None,
        };
        let mouse = |kind| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let down = mouse(MouseEventKind::Down(button));
        self.app.on_touch(down, Some(touched));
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
        let (column, row) = self.find("3 Message", true);
        self.touch((column + 2, row + 1), MouseButton::Left);
    }

    fn long_press(&mut self, words: &str) {
        self.touch(self.find(words, false), MouseButton::Right);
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

#[test]
fn what_leaves_the_user_in_the_message_box_leaves_the_keyboard_as_it_is() {
    type Step = fn(&mut Phone);
    let cases: [(&str, Step, Step); 5] = [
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
                // The phone's own key for it.
                phone.keyboard = false;
                phone.follow(GestureFocus::None);
            }
            tap(&mut phone);
            assert_eq!(phone.keyboard, keyboard, "{what}");
        }
    }
}

#[test]
fn what_leads_out_of_the_message_box_closes_the_keyboard_and_opens_none() {
    type Step = fn(&mut Phone);
    let cases: [(&str, Step); 6] = [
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
        tablet.terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        tablet.follow(GestureFocus::None);
        tablet.tap_box();
        assert!(tablet.keyboard);
        tablet.tap(room);
        assert!(tablet.shows(title), "{}", tablet.screen());
        assert!(!tablet.keyboard, "{title}");
    }
}

/// The phone closes its keyboard by itself, too: with a key of its own. The box still has the keys
/// then, and a window over it that is closed leaves them there.
#[test]
fn a_keyboard_that_was_put_away_does_not_come_back_as_a_window_closes() {
    let mut phone = Phone::writing_in("rust");
    phone.keyboard = false;
    phone.follow(GestureFocus::None);
    phone.long_press(OTHERS);
    assert!(phone.shows("Reply "), "{}", phone.screen());
    phone.tap("3 Message");
    assert!(!phone.shows("Reply "), "{}", phone.screen());
    assert!(!phone.keyboard);
}
