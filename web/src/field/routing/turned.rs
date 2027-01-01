//! What Enter does in the composer of a phone or tablet while the page changes its size: the keyboard
//! on the screen opens and closes, the phone is turned, a real keyboard is there. The page's sizes go
//! through the tracker that judges them, as in the shell. The letters come as real keys
//! (`key_code` 65, `code` `KeyA`), which an iPhone's own keyboard sends, too.

use matrix_rat_engine::engine::{KeyCode, KeyEvent, TextKind};

use super::{FieldKeyAction, HardwareKeyboard, route_field_key};
use crate::field::tests::{NONE, down};
use crate::keybar::ModifierLatch;
use crate::keys::KeyDown;
use crate::viewport::{KeyboardSample, KeyboardTracker, VisualViewportMetrics};

const NEW_LINE: FieldKeyAction = FieldKeyAction::Native;
const SENDS: FieldKeyAction = FieldKeyAction::Engine(KeyEvent::new(KeyCode::Enter, NONE));

/// A touch screen with the focus in the composer.
struct Touch {
    screen: (f64, f64),
    page: KeyboardTracker,
    keyboard: HardwareKeyboard,
}

impl Touch {
    fn new(screen: (f64, f64)) -> Self {
        Self {
            screen,
            page: KeyboardTracker::default(),
            keyboard: HardwareKeyboard::default(),
        }
    }

    /// The page's sizes now: of its layout, and of what is in sight of it.
    fn is(&mut self, width: f64, layout_h: f64, height: f64, scale: f64) {
        self.page.update(KeyboardSample {
            layout_h,
            metrics: VisualViewportMetrics {
                width,
                height,
                offset_top: 0.0,
                offset_left: 0.0,
                scale,
            },
            text_focused: true,
            screen: Some(self.screen),
            scroll_y: 0.0,
            at_ms: 0.0,
        });
    }

    /// The page's size where the keyboard makes the layout smaller, too.
    fn size(&mut self, width: f64, height: f64) {
        self.is(width, height, height, 1.0);
    }

    fn press(&mut self, key: &KeyDown<'_>) -> FieldKeyAction {
        self.keyboard.follow(self.page.state());
        route_field_key(
            key,
            &mut ModifierLatch::default(),
            TextKind::Composer,
            false,
            true,
            false,
            &mut self.keyboard,
        )
    }

    fn real_one_in_use(&mut self) -> bool {
        self.keyboard.follow(self.page.state());
        self.keyboard.in_use()
    }

    fn enter(&mut self) -> FieldKeyAction {
        self.press(&KeyDown {
            key_code: 13,
            ..down("Enter", "Enter")
        })
    }

    /// Enter at once, and after a letter.
    fn enters(&mut self) -> [FieldKeyAction; 2] {
        let at_once = self.enter();
        let letter = self.press(&KeyDown {
            key_code: 65,
            ..down("a", "KeyA")
        });
        assert_eq!(letter, FieldKeyAction::Native);
        [at_once, self.enter()]
    }
}

#[test]
fn enter_makes_a_new_line_however_a_phone_is_turned_while_its_keyboard_is_open() {
    // The home screen's app, where the layout goes along with the keyboard.
    let mut phone = Touch::new((402.0, 874.0));
    phone.size(402.0, 812.0);
    for _ in 0..3 {
        for (width, height) in [(402.0, 416.0), (874.0, 150.0), (402.0, 416.0)] {
            phone.size(width, height);
            assert_eq!(phone.enters(), [NEW_LINE; 2], "{width}x{height}");
        }
    }
    // A browser whose keyboard only covers the page.
    let mut phone = Touch::new((402.0, 874.0));
    phone.is(402.0, 714.0, 714.0, 1.0);
    for _ in 0..3 {
        for (width, layout_h, height) in [
            (402.0, 714.0, 384.0),
            (874.0, 340.0, 150.0),
            (402.0, 714.0, 384.0),
        ] {
            phone.is(width, layout_h, height, 1.0);
            assert_eq!(phone.enters(), [NEW_LINE; 2], "{width}x{height}");
        }
    }
}

#[test]
fn enter_makes_a_new_line_after_a_turn_that_the_browser_tells_of_in_steps() {
    let mut phone = Touch::new((402.0, 874.0));
    phone.size(402.0, 812.0);
    phone.size(402.0, 416.0);
    assert_eq!(phone.enters(), [NEW_LINE; 2]);
    // The new width comes first, with the height that the keyboard left before the turn or with
    // what it would leave now if it kept its own.
    for first in [416.0, 6.0] {
        phone.size(874.0, first);
        phone.size(874.0, 150.0);
        assert_eq!(phone.enters(), [NEW_LINE; 2], "sideways after {first}");
        phone.size(402.0, 150.0);
        phone.size(402.0, 416.0);
        assert_eq!(phone.enters(), [NEW_LINE; 2], "upright after {first}");
    }
}

#[test]
fn enter_makes_a_new_line_in_a_zoomed_page_with_the_keyboard_open() {
    let mut phone = Touch::new((402.0, 874.0));
    phone.size(402.0, 812.0);
    phone.size(402.0, 416.0);
    assert_eq!(phone.enters(), [NEW_LINE; 2]);
    phone.is(201.0, 416.0, 208.0, 2.0);
    assert_eq!(phone.enters(), [NEW_LINE; 2]);
    phone.size(402.0, 416.0);
    assert_eq!(phone.enters(), [NEW_LINE; 2]);
    // And a real keyboard stays one.
    phone.size(402.0, 812.0);
    assert_eq!(phone.enters()[1], SENDS);
    phone.is(201.0, 812.0, 406.0, 2.0);
    assert_eq!(phone.enters(), [SENDS; 2]);
}

#[test]
fn a_keyboard_that_came_and_went_between_two_keys_forgets_the_real_one() {
    let mut phone = Touch::new((402.0, 874.0));
    phone.size(402.0, 812.0);
    assert_eq!(phone.enters(), [NEW_LINE, SENDS]);
    phone.size(402.0, 416.0);
    phone.size(402.0, 812.0);
    assert_eq!(phone.enters(), [NEW_LINE, SENDS]);
}

#[test]
fn a_real_keyboard_sends_with_enter_before_and_after_a_turn() {
    // The screen, then the page upright and sideways with a real keyboard's strip at its lower
    // edge: a phone, a tablet, and a tablet whose browser has its bars above the page.
    let devices = [
        ((402.0, 874.0), (402.0, 744.0), (874.0, 334.0)),
        ((768.0, 1024.0), (768.0, 931.0), (1024.0, 675.0)),
        ((800.0, 1280.0), (800.0, 1062.0), (1280.0, 582.0)),
    ];
    for (screen, upright, sideways) in devices {
        let mut touch = Touch::new(screen);
        touch.size(upright.0, upright.1);
        assert_eq!(touch.enters(), [NEW_LINE, SENDS], "{screen:?}");
        for (width, height) in [sideways, upright, sideways] {
            touch.size(width, height);
            assert_eq!(touch.enters(), [SENDS; 2], "{width}x{height}");
        }
    }
}

/// A letter tells of a real keyboard for the focus, too, which asks more of it than Enter does.
#[test]
fn a_key_tells_of_a_real_keyboard_in_use_only_while_the_phones_own_is_closed() {
    let letter = KeyDown {
        key_code: 65,
        ..down("a", "KeyA")
    };
    let proofs = [letter, down("ArrowDown", "ArrowDown"), down("1", "Digit1")];
    for proof in proofs {
        let mut phone = Touch::new((402.0, 874.0));
        phone.size(402.0, 812.0);
        // A Return, and what an input method is busy with, tell nothing.
        phone.enter();
        phone.press(&KeyDown {
            key_code: 229,
            ..proof
        });
        assert!(!phone.real_one_in_use());
        phone.press(&proof);
        assert!(phone.real_one_in_use(), "{}", proof.key);
        // The phone's own opens, has keys that look the same, and closes again.
        phone.size(402.0, 416.0);
        assert!(!phone.real_one_in_use());
        phone.press(&proof);
        assert!(!phone.real_one_in_use());
        phone.size(402.0, 812.0);
        assert!(!phone.real_one_in_use(), "{}", proof.key);
        phone.press(&proof);
        assert!(phone.real_one_in_use());
    }
}
