//! The sizes that an iPhone told of while it was turned with its keyboard open and back, one by one
//! with their moments, and what they mean for the page and for Enter.

use super::super::{KeyboardSample, KeyboardState, KeyboardTracker, VisualViewportMetrics};
use crate::field::HardwareKeyboard;
use crate::keys::{KeyDown, only_on_a_real_keyboard};

const PHONE: (f64, f64) = (402.0, 874.0);

fn down<'a>(key: &'a str, code: &'a str) -> KeyDown<'a> {
    KeyDown {
        key,
        code,
        ..KeyDown::default()
    }
}

/// A device with its page, and what was told of it last.
struct Device {
    screen: (f64, f64),
    page: KeyboardTracker,
    keyboard: HardwareKeyboard,
    now: f64,
    focused: bool,
}

/// What a look at the page finds: the height it gets, and whether the keyboard counts as open.
type Found = (f64, bool);

impl Device {
    fn new(ios: bool, screen: (f64, f64)) -> Self {
        Self {
            screen,
            page: KeyboardTracker::new(ios),
            keyboard: HardwareKeyboard::default(),
            now: 0.0,
            focused: false,
        }
    }

    /// The browser tells of a size, this long after the last one.
    fn told(&mut self, after_ms: f64, width: f64, height: f64) -> Found {
        self.now += after_ms;
        let sample = KeyboardSample {
            layout_h: height,
            metrics: VisualViewportMetrics {
                width,
                height,
                offset_top: 0.0,
                offset_left: 0.0,
                scale: 1.0,
            },
            text_focused: self.focused,
            screen: Some(self.screen),
            scroll_y: 0.0,
            at_ms: self.now,
        };
        let open = self.page.update(sample);
        assert_eq!(open, self.page.state().open);
        let pin = self.page.pin(sample).expect("a page that is not zoomed");
        assert_eq!(pin.width, width);
        (pin.height, open)
    }

    /// The same size for a while, as the beat finds it.
    fn stays(&mut self, beats: usize, width: f64, height: f64) -> Found {
        (0..beats)
            .map(|_| self.told(250.0, width, height))
            .last()
            .expect("at least one beat")
    }

    fn focus(&mut self, focused: bool) {
        self.focused = focused;
    }

    /// Types a letter as an iPhone's own keyboard and a real one both send it, and says whether
    /// Enter sends then.
    fn enter_sends(&mut self) -> bool {
        self.keyboard.follow(self.page.state());
        self.keyboard.observe_field_keydown(&KeyDown {
            key_code: 65,
            ..down("a", "KeyA")
        });
        self.keyboard.is_active()
    }

    /// The page with its keyboard closed and then open, long enough to be known.
    fn typing_upright(&mut self) {
        assert_eq!(self.stays(3, 402.0, 812.0), (812.0, false));
        self.focus(true);
        assert_eq!(self.told(100.0, 402.0, 812.0), (812.0, false));
        assert_eq!(self.told(100.0, 402.0, 416.0), (416.0, true));
        assert_eq!(self.stays(3, 402.0, 416.0), (416.0, true));
    }

    /// Turned sideways and back, up to the moment when the phone lies still again.
    fn turned_and_back(&mut self) {
        for (after, width, height) in [
            (100.0, 874.0, 334.0),
            (10.0, 874.0, 6.0),
            (10.0, 874.0, 334.0),
            (300.0, 874.0, 110.0),
            (10.0, 874.0, 334.0),
        ] {
            self.told(after, width, height);
        }
        self.stays(9, 874.0, 334.0);
        for (after, height) in [(100.0, 520.0), (100.0, 744.0), (200.0, 744.0)] {
            self.told(after, 402.0, height);
        }
        self.told(100.0, 402.0, 416.0);
        self.stays(4, 402.0, 416.0);
    }
}

#[test]
fn an_iphone_that_was_turned_with_its_keyboard_open_is_understood_at_every_moment() {
    let mut phone = Device::new(true, PHONE);
    phone.typing_upright();
    assert!(!phone.enter_sends());
    // Sideways: only the strip is missing once it lies still. How much the keyboard leaves was
    // never seen this way, so the page keeps what it is told.
    for (after, height) in [
        (100.0, 334.0),
        (10.0, 6.0),
        (10.0, 334.0),
        (300.0, 334.0),
        (10.0, 110.0),
        (10.0, 334.0),
        (250.0, 334.0),
        (2250.0, 334.0),
    ] {
        assert_eq!(phone.told(after, 874.0, height), (height, true), "{height}");
        assert!(!phone.enter_sends(), "{height}");
    }
    // Back: the strip first, then the truth.
    for (after, told, page) in [
        (100.0, 520.0, 520.0),
        (100.0, 744.0, 416.0),
        (200.0, 744.0, 416.0),
        (100.0, 416.0, 416.0),
        (9500.0, 416.0, 416.0),
    ] {
        assert_eq!(phone.told(after, 402.0, told), (page, true), "{told}");
        assert!(!phone.enter_sends(), "{told}");
    }
    assert_eq!(phone.page.state().openings, 1);
    // iOS puts the keyboard away and leaves the focus in the field: the page is whole.
    assert_eq!(phone.told(33_000.0, 402.0, 812.0), (812.0, false));
    assert_eq!(phone.stays(8, 402.0, 812.0), (812.0, false));
    // The focus goes.
    phone.focus(false);
    assert_eq!(phone.stays(4, 402.0, 812.0), (812.0, false));
    // The second opening: only the strip is told of, and the whole keyboard is there.
    phone.focus(true);
    assert_eq!(phone.told(11_000.0, 402.0, 812.0), (812.0, false));
    assert_eq!(phone.told(100.0, 402.0, 744.0), (416.0, true));
    assert_eq!(phone.stays(20, 402.0, 744.0), (416.0, true));
    assert!(!phone.enter_sends());
    let twice = KeyboardState {
        open: true,
        openings: 2,
    };
    assert_eq!(phone.page.state(), twice);
}

#[test]
fn the_page_is_whole_as_soon_as_the_focus_goes_and_a_later_opening_is_understood_again() {
    let mut phone = Device::new(true, PHONE);
    phone.typing_upright();
    phone.turned_and_back();
    for _ in 0..3 {
        // On its way down the keyboard is told of as the strip alone, perhaps for a while.
        phone.focus(false);
        assert_eq!(phone.told(20.0, 402.0, 744.0), (744.0, false));
        assert_eq!(phone.stays(3, 402.0, 744.0), (744.0, false));
        assert_eq!(phone.told(20.0, 402.0, 812.0), (812.0, false));
        phone.focus(true);
        assert_eq!(phone.told(20.0, 402.0, 812.0), (812.0, false));
        assert_eq!(phone.told(100.0, 402.0, 744.0), (416.0, true));
        assert!(!phone.enter_sends());
    }
}

#[test]
fn the_keyboards_height_is_learned_anew_when_it_is_told_right_after_a_turn() {
    let mut phone = Device::new(true, PHONE);
    phone.typing_upright();
    phone.turned_and_back();
    // A higher one, its emoji for example. What passes by is not learned.
    assert_eq!(phone.told(100.0, 402.0, 300.0), (300.0, true));
    assert_eq!(phone.told(100.0, 402.0, 380.0), (380.0, true));
    assert_eq!(phone.told(50.0, 402.0, 744.0), (416.0, true));
    assert_eq!(phone.stays(3, 402.0, 380.0), (380.0, true));
    assert_eq!(phone.told(50.0, 402.0, 744.0), (380.0, true));
}

#[test]
fn a_keyboard_that_was_seen_sideways_before_the_turn_is_known_there_too() {
    let mut phone = Device::new(true, PHONE);
    phone.stays(3, 874.0, 402.0);
    phone.focus(true);
    assert_eq!(phone.stays(3, 874.0, 150.0), (150.0, true));
    // Upright with it, and sideways again.
    assert_eq!(phone.stays(3, 402.0, 416.0), (416.0, true));
    assert_eq!(phone.stays(3, 874.0, 334.0), (150.0, true));
    assert!(!phone.enter_sends());
}

#[test]
fn a_page_that_was_never_seen_without_its_keyboard_keeps_the_height_it_is_told() {
    let mut phone = Device::new(true, PHONE);
    phone.focus(true);
    assert_eq!(phone.stays(3, 402.0, 416.0), (416.0, true));
    assert_eq!(phone.stays(3, 874.0, 334.0), (334.0, true));
    assert_eq!(phone.stays(3, 402.0, 744.0), (744.0, true));
    assert!(!phone.enter_sends());
    // The keyboard goes and leaves the focus: nobody knows that this is the whole page, which is
    // lower than the screen. It is not made smaller for that, and Enter stays a new line.
    assert_eq!(phone.stays(3, 402.0, 812.0), (812.0, true));
    assert!(!phone.enter_sends());
    // Once it was seen without a focus, it is known.
    phone.focus(false);
    assert_eq!(phone.stays(3, 402.0, 812.0), (812.0, false));
    phone.focus(true);
    assert_eq!(phone.told(20.0, 402.0, 812.0), (812.0, false));
    assert_eq!(phone.told(100.0, 402.0, 744.0), (416.0, true));
}

#[test]
fn a_focus_that_a_turn_takes_away_and_gives_back_changes_nothing() {
    let mut phone = Device::new(true, PHONE);
    phone.typing_upright();
    phone.focus(false);
    assert_eq!(phone.told(20.0, 874.0, 334.0), (334.0, false));
    phone.focus(true);
    assert_eq!(phone.stays(3, 874.0, 334.0), (334.0, true));
    assert_eq!(phone.told(20.0, 402.0, 744.0), (416.0, true));
    assert!(!phone.enter_sends());
}

#[test]
fn who_has_a_real_keyboard_from_the_start_keeps_the_page_and_sends_with_enter() {
    let mut phone = Device::new(true, PHONE);
    assert_eq!(phone.stays(3, 402.0, 812.0), (812.0, false));
    phone.focus(true);
    for _ in 0..2 {
        assert_eq!(phone.stays(3, 402.0, 744.0), (744.0, false));
        assert!(phone.enter_sends());
        assert_eq!(phone.stays(3, 874.0, 334.0), (334.0, false));
        assert!(phone.enter_sends());
    }
}

#[test]
fn a_key_that_only_a_real_keyboard_has_gives_the_page_back_what_it_is_told() {
    let mut phone = Device::new(true, PHONE);
    phone.typing_upright();
    phone.turned_and_back();
    assert_eq!(phone.told(100.0, 402.0, 744.0), (416.0, true));
    assert!(phone.page.real_key());
    assert!(!phone.page.real_key());
    assert_eq!(phone.told(0.0, 402.0, 744.0), (744.0, false));
    assert!(phone.enter_sends());
}

#[test]
fn a_keyboard_that_is_closed_as_the_phone_is_turned_leaves_nothing_to_doubt() {
    let mut phone = Device::new(true, PHONE);
    phone.typing_upright();
    phone.focus(false);
    assert_eq!(phone.stays(3, 402.0, 812.0), (812.0, false));
    assert_eq!(phone.stays(3, 874.0, 402.0), (402.0, false));
    assert_eq!(phone.stays(3, 402.0, 812.0), (812.0, false));
    // And a real keyboard is connected.
    phone.focus(true);
    assert_eq!(phone.stays(3, 402.0, 744.0), (744.0, false));
    assert!(phone.enter_sends());
}

#[test]
fn another_browser_with_the_same_sizes_is_believed() {
    let mut phone = Device::new(false, PHONE);
    phone.typing_upright();
    assert_eq!(phone.stays(3, 874.0, 334.0), (334.0, false));
    assert_eq!(phone.stays(3, 402.0, 416.0), (416.0, true));
    assert_eq!(phone.told(100.0, 402.0, 744.0), (744.0, false));
}

#[test]
fn a_window_that_is_not_as_wide_as_the_screen_is_believed() {
    // Two apps side by side on a tablet, that is turned with the keyboard open.
    let mut tablet = Device::new(true, (820.0, 1180.0));
    tablet.stays(3, 400.0, 1100.0);
    tablet.focus(true);
    assert_eq!(tablet.stays(3, 400.0, 700.0), (700.0, true));
    assert_eq!(tablet.stays(3, 580.0, 740.0), (740.0, true));
    assert_eq!(tablet.stays(3, 400.0, 1030.0), (1030.0, false));
}

#[test]
fn a_phones_own_keyboard_sends_nothing_that_ends_the_doubt() {
    let real = [
        "ArrowLeft",
        "ArrowUp",
        "Escape",
        "Home",
        "PageDown",
        "F1",
        "F12",
    ];
    for key in real {
        assert!(only_on_a_real_keyboard(&down(key, key)), "{key}");
    }
    let chord = |ctrl, meta| KeyDown {
        ctrl,
        meta,
        ..down("a", "KeyA")
    };
    assert!(only_on_a_real_keyboard(&chord(true, false)));
    assert!(only_on_a_real_keyboard(&chord(false, true)));
    assert!(!only_on_a_real_keyboard(&chord(false, false)));
    for key in [
        "F",
        "Fn",
        "Enter",
        "Backspace",
        "Shift",
        "Tab",
        " ",
        "1",
        "Unidentified",
    ] {
        assert!(!only_on_a_real_keyboard(&down(key, key)), "{key}");
    }
    // An input method is busy with it.
    let composing = KeyDown {
        composing: true,
        ..down("ArrowRight", "ArrowRight")
    };
    assert!(!only_on_a_real_keyboard(&composing));
    let taken = KeyDown {
        key_code: 229,
        ..down("ArrowRight", "ArrowRight")
    };
    assert!(!only_on_a_real_keyboard(&taken));
}
