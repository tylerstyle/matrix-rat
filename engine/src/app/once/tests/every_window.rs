//! A key that is held down, in every window there is: what goes on by every press of it goes on
//! while it is held, and what takes a row away takes one.

use super::*;
use crate::ui::rows_in_view::{LISTS, Seat};

/// Low enough that a text of some lines does not fit.
const LOW: u16 = 12;

/// The keys that also are letters, and scroll a text.
const SCROLL: [&str; 3] = ["j", "k", "space"];

fn windows() -> impl Iterator<Item = &'static str> {
    let all = fixtures().into_iter().chain(extra_sweep_fixtures());
    all.map(|window| window.name)
}

/// What is on a low screen.
fn low(browser: &mut Browser) -> String {
    let mut terminal = Terminal::new(TestBackend::new(100, LOW)).unwrap();
    let app = &mut browser.app;
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    terminal.backend().to_string()
}

#[test]
fn a_letter_that_scrolls_by_every_press_scrolls_on_while_it_is_held() {
    let mut wrong = Vec::new();
    let mut scrolled = 0;
    for window in windows() {
        for name in SCROLL {
            let mut browser = Browser::with(window);
            // (In a list a letter moves, or does something with a row.)
            if browser.app.target_text().is_some() || browser.app.list_keys().is_some() {
                continue;
            }
            low(&mut browser);
            // (From the end where there is something in the way of the key.)
            if name == "k" {
                browser.app.on_event(InputEvent::Key(named("end")));
            }
            let mut seen = vec![low(&mut browser)];
            for _ in 0..2 {
                browser.app.on_event(InputEvent::Key(named(name)));
                seen.push(low(&mut browser));
            }
            let moves = seen[0] != seen[1] && seen[1] != seen[2] && seen[0] != seen[2];
            if !moves || browser.commands.try_recv().is_ok() {
                continue;
            }
            scrolled += 1;
            let kind = KeyEventKind::Repeat;
            let held = KeyEvent {
                kind,
                ..named(name)
            };
            if !browser.app.goes_on(held) {
                wrong.push(format!(
                    "{window}: every press of {name} goes on, but not {name} held down. Name the \
                     window in `shows_a_text` in engine/src/app/once.rs"
                ));
            }
        }
    }
    none(&wrong);
    assert!(scrolled >= 9, "{scrolled}");
}

/// Also with something typed in the field of the window, in which Del then has nothing to delete.
#[test]
fn del_that_is_held_down_takes_one_row_away() {
    let in_inventory = windows().map(|name| (name, false));
    let filled = LISTS.iter().map(|list| (list.name, true));
    let mut wrong = Vec::new();
    for (name, filled) in in_inventory.chain(filled) {
        for typed in ["", "a"] {
            let start = || {
                let mut browser = Browser::new();
                if filled {
                    let list = LISTS.iter().find(|list| list.name == name).unwrap();
                    let seat = Seat::take(list, 80);
                    (browser.app, browser.commands) = (seat.app, seat.commands);
                    browser.app.set_platform(Platform::Browser);
                } else {
                    browser = Browser::with(name);
                }
                if browser.app.target_text().is_some() {
                    browser.app.on_paste(typed);
                }
                browser.shown();
                browser
            };
            if !once(start, named("delete")) {
                wrong.push(format!(
                    "{name}, with \"{typed}\" typed: Del does more while it is held down. If it \
                     takes a row away, name the window in `deletes_a_row` in \
                     engine/src/app/once.rs"
                ));
            }
        }
    }
    none(&wrong);
}
