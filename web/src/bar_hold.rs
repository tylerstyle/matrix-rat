//! A key of the key bar that a finger or the mouse stays on. An arrow goes on, as on a keyboard, and
//! `Ctrl` and `Alt` stay down for the keys after them. Every other key counts once, as it is let go,
//! however long that takes. The rules are here; `listen/pointers.rs` has the finger and the clock.

use std::time::Duration;

use matrix_rat_engine::engine::{BarKey, Instant};

use crate::pointer::MOVE_TOLERANCE_PX;

/// From one step of an arrow to the next.
pub const STEP: Duration = Duration::from_millis(80);
/// An arrow stops by itself after this: what ends it is told by the browser, which may miss a lift.
pub const LONGEST: Duration = Duration::from_secs(30);

/// What a key does that is held for longer than a tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenHeld {
    /// It stays down for the keys after it.
    Locks,
    /// It does again and again what it does.
    GoesOn,
    /// Nothing more than after a tap: it counts as it is let go.
    CountsOnce,
}

pub fn when_held(key: BarKey) -> WhenHeld {
    match key {
        BarKey::Ctrl | BarKey::Alt => WhenHeld::Locks,
        BarKey::Left | BarKey::Up | BarKey::Down | BarKey::Right => WhenHeld::GoesOn,
        // (Enter answers questions and sends.)
        BarKey::Enter
        | BarKey::Esc
        | BarKey::Tab
        | BarKey::Palette
        | BarKey::Paste
        | BarKey::Record => WhenHeld::CountsOnce,
    }
}

/// Which press it is that holds the key, by the number that the listener gave it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldBy {
    Finger(u64),
    Mouse(u64),
}

/// A key of the key bar that is held.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarHold {
    pub by: HeldBy,
    pub key: BarKey,
    /// Where on the page the finger came down.
    from: (f64, f64),
    /// Where it is now.
    pub at: (f64, f64),
    since: Instant,
}

impl BarHold {
    /// `key` is held from `now` on, by a finger that came down at `from`.
    pub fn new(by: HeldBy, key: BarKey, from: (f64, f64), now: Instant) -> Self {
        Self {
            by,
            key,
            from,
            at: from,
            since: now,
        }
    }

    /// Whether the finger is still on its key, where `key_at` says which key stands at a point. It
    /// may have moved as far as for a tap; and the key itself may have gone, with the whole bar.
    pub fn is_on_its_key(&self, key_at: impl Fn((f64, f64)) -> Option<BarKey>) -> bool {
        let moved = (self.at.0 - self.from.0).hypot(self.at.1 - self.from.1);
        key_at(self.at) == Some(self.key)
            || (moved < MOVE_TOLERANCE_PX && key_at(self.from) == Some(self.key))
    }

    /// How long it is from a step that is made `now` to the next one: a step that came late is not
    /// made up for. `None` where there is to be no step now, nor any later.
    pub fn next_step(&self, now: Instant) -> Option<Duration> {
        let goes_on = when_held(self.key) == WhenHeld::GoesOn;
        (goes_on && now.duration_since(self.since) < LONGEST).then_some(STEP)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [BarKey; 12] = [
        BarKey::Palette,
        BarKey::Esc,
        BarKey::Tab,
        BarKey::Ctrl,
        BarKey::Alt,
        BarKey::Enter,
        BarKey::Left,
        BarKey::Up,
        BarKey::Down,
        BarKey::Right,
        BarKey::Paste,
        BarKey::Record,
    ];

    fn held(key: BarKey) -> BarHold {
        BarHold::new(HeldBy::Finger(1), key, (100.0, 500.0), Instant::now())
    }

    #[test]
    fn only_an_arrow_goes_on_while_it_is_held() {
        let goes_on: Vec<BarKey> = ALL
            .into_iter()
            .filter(|key| held(*key).next_step(Instant::now()).is_some())
            .collect();
        assert_eq!(
            goes_on,
            [BarKey::Left, BarKey::Up, BarKey::Down, BarKey::Right]
        );
        for key in ALL {
            let locks = when_held(key) == WhenHeld::Locks;
            assert_eq!(locks, matches!(key, BarKey::Ctrl | BarKey::Alt), "{key:?}");
        }
    }

    /// A page in the background, or one with a lot to do, comes to its clock late.
    #[test]
    fn an_arrow_steps_every_80_ms_and_makes_up_for_none() {
        let hold = held(BarKey::Down);
        for late in [0, 80, 81, 500, 20_000, 29_999] {
            let now = hold.since + Duration::from_millis(late);
            assert_eq!(hold.next_step(now), Some(Duration::from_millis(80)));
        }
    }

    #[test]
    fn an_arrow_stops_by_itself_after_half_a_minute() {
        let hold = held(BarKey::Down);
        let (mut now, mut steps) = (hold.since, 0);
        while let Some(wait) = hold.next_step(now) {
            now += wait;
            steps += 1;
        }
        assert_eq!(now.duration_since(hold.since), Duration::from_secs(30));
        assert_eq!(steps, 375);
    }

    /// The key is some 30 pixels wide and one row high: a thumb that rolls a little is on it.
    #[test]
    fn a_finger_that_leaves_the_key_lets_go_of_it() {
        let left = |(x, y): (f64, f64)| {
            let on = (90.0..120.0).contains(&x) && (492.0..509.0).contains(&y);
            on.then_some(BarKey::Left)
        };
        let at = |x, y| BarHold {
            at: (x, y),
            ..held(BarKey::Left)
        };
        assert!(at(100.0, 500.0).is_on_its_key(left));
        // Anywhere on the key, and a little beside it.
        assert!(at(119.0, 493.0).is_on_its_key(left));
        assert!(at(100.0, 509.9).is_on_its_key(left));
        // Farther off, above it or on the next key.
        assert!(!at(100.0, 511.0).is_on_its_key(left));
        assert!(!at(121.0, 500.0).is_on_its_key(left));
        assert!(!at(f64::NAN, 500.0).is_on_its_key(left));
    }

    /// The bar goes down with the phone's keyboard, or another key takes the place of this one.
    #[test]
    fn a_key_that_goes_from_under_the_finger_is_held_no_longer() {
        let hold = held(BarKey::Left);
        assert!(!hold.is_on_its_key(|_| None));
        assert!(!hold.is_on_its_key(|_| Some(BarKey::Up)));
        assert!(hold.is_on_its_key(|_| Some(BarKey::Left)));
    }
}
