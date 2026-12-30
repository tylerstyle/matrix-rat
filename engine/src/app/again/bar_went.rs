//! A tap on a key of a phone's key bar may open a window that needs no keyboard: that closes, and
//! the bar goes down with it. A second tap on the same spot, right after the first, was still
//! meant for the key, and does nothing to the row that stands there now.

use std::time::Duration;

use super::Screen;
use crate::action::Action;
use crate::input::KeyCode;
use crate::keybar::BarKey;
use crate::modal::Modal;
use crate::time::given::GivenClock;
use crate::ui::hit::HitId;

/// How wide a phone's screen is, and how high without the keyboard.
const PHONE: (u16, u16) = (41, 50);

/// How high it is with the keyboard open, on one phone or another: with it the keys of the bar stand
/// elsewhere.
const TYPING: std::ops::Range<u16> = 16..36;

const QUICK: Duration = Duration::from_millis(100);
const LATER: Duration = Duration::from_millis(600);

/// A tap with a finger, as the page brings it: on the key bar as the key.
fn finger(screen: &mut Screen, at: (u16, u16)) {
    match screen.app.key_bar_hit(at.0, at.1) {
        Some(key) => {
            if let Some(event) = screen.app.press_bar_key(key) {
                screen.app.on_event(event);
            }
            screen.draw();
        }
        None => screen.tap(at),
    }
}

/// The middle of a key of the bar.
fn key(screen: &Screen, key: BarKey) -> (u16, u16) {
    let at = screen.app.hits.rect_of(HitId::KeyBar(key));
    let at = at.unwrap_or_else(|| panic!("{key:?}\n{}", screen.text()));
    (at.x + at.width / 2, at.y + at.height / 2)
}

/// The palette, with `typed` in its field, on a screen that is `height` rows high.
fn palette(typed: &str, height: u16) -> Screen {
    let mut screen = Screen::new((PHONE.0, height));
    screen.app.perform(Action::OpenPalette);
    screen.draw();
    for c in typed.chars() {
        screen.key(KeyCode::Char(c));
    }
    screen
}

/// Which entry of the palette is chosen.
fn chosen(screen: &Screen) -> usize {
    let Some(Modal::Palette(palette)) = &screen.app.modal else {
        panic!("{}", screen.text());
    };
    palette.place.selected
}

/// What `entry` of the palette opens, chosen with a tap on the bar's Enter while the keyboard left
/// `height` rows; and where that tap was.
fn opened(entry: &str, height: u16) -> (Screen, (u16, u16)) {
    let mut screen = palette(entry, height);
    let at = key(&screen, BarKey::Enter);
    finger(&mut screen, at);
    screen.resize(PHONE);
    let is_palette = matches!(screen.app.modal, None | Some(Modal::Palette(_)));
    assert!(!is_palette, "{entry}\n{}", screen.text());
    assert_eq!(screen.app.key_bar_hit(at.0, at.1), None);
    screen.sent();
    (screen, at)
}

/// Whether the tap did anything: a row is chosen at least, a setting is switched, Room info asks
/// whether to leave.
fn did_something(screen: &mut Screen, before: &str) -> bool {
    !screen.sent().is_empty() || screen.text() != before
}

#[test]
fn a_second_tap_on_a_key_that_went_does_nothing_to_the_row_that_is_there_now() {
    let clock = GivenClock::start();
    for entry in ["settings", "room info"] {
        let mut acted = 0;
        for height in TYPING {
            let (mut screen, at) = opened(entry, height);
            let before = screen.text();
            // (Counted from the one on the key.)
            for beside in [at, (at.0 + 1, at.1), at] {
                clock.pass(QUICK);
                finger(&mut screen, beside);
                assert!(
                    !did_something(&mut screen, &before),
                    "{entry}, {height}\n{before}\n{}",
                    screen.text()
                );
            }

            let (mut screen, at) = opened(entry, height);
            let before = screen.text();
            clock.pass(LATER);
            finger(&mut screen, at);
            acted += usize::from(did_something(&mut screen, &before));
        }
        // (There are lines without anything to press.)
        assert_ne!(acted, 0, "{entry}: nothing stood where the key was");
    }
}

/// Only that spot is meant: whoever goes on elsewhere means what is there, however quickly.
#[test]
fn a_quick_tap_elsewhere_in_the_window_counts() {
    let clock = GivenClock::start();
    let mut elsewhere = 0;
    for height in TYPING {
        let (mut screen, at) = opened("settings", height);
        // (A key is three lines high at most, and what is right beside it counts as the key.)
        let row = screen.find("Read receipts");
        let Some(row) = row.filter(|row| row.1.abs_diff(at.1) > 2) else {
            continue;
        };
        elsewhere += 1;
        let before = screen.text();
        clock.pass(QUICK);
        finger(&mut screen, row);
        assert!(did_something(&mut screen, &before), "{height}\n{before}");
    }
    assert_ne!(elsewhere, 0);
}

/// Several quick taps on an arrow are as many arrows, with a finger and with a mouse, also when
/// the bar moves by a row between them.
#[test]
fn every_quick_tap_on_a_key_that_is_there_counts() {
    let clock = GivenClock::start();
    for tap in [finger, Screen::tap] {
        for heights in [[23, 23, 23], [23, 24, 25], [23, 22, 21]] {
            let mut screen = palette("", heights[0]);
            for (taps, height) in heights.into_iter().enumerate() {
                screen.resize((PHONE.0, height));
                assert_eq!(chosen(&screen), taps, "{heights:?}\n{}", screen.text());
                let down = key(&screen, BarKey::Down);
                tap(&mut screen, down);
                clock.pass(QUICK);
            }
            assert_eq!(chosen(&screen), 3, "{heights:?}\n{}", screen.text());
        }
    }
}
