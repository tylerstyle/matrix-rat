//! What an iPhone keeps to itself about its keyboard once it was turned with it open.
//!
//! Until the page is loaded anew, iOS then takes only the height of the strip off the page that
//! lies at the lower edge beside a real keyboard: while the phone is held the other way, and each
//! time the keyboard opens later. The whole keyboard lies over the page all the same. The first
//! report after turning back is right, so a right one proves nothing for the next.
//!
//! The same little that is missing is the truth where somebody types on a real keyboard. So
//! nothing here is doubted before such a turn, and a key that only a real keyboard has ends the
//! doubt ([`crate::keys::only_on_a_real_keyboard`]).

use super::{KEYBOARD_OPEN_THRESHOLD_PX, KeyboardSample};

/// How long the page has to keep a height before something is learned from it (milliseconds). A
/// turn and a moving keyboard go through others, each for less; the shell looks every 250 ms.
const STEADY_MS: f64 = 400.0;

/// Less than this is left by no keyboard, only by a wrong report in the middle of a turn.
const LEAST_LEFT_PX: f64 = 100.0;

/// More than this has to be missing of the height to count as missing at all.
const ROUNDING_PX: f64 = 1.0;

/// What was seen of the page while the phone was held one way.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Seen {
    /// Its height without a keyboard: the largest one that stayed while no text field had the
    /// focus.
    whole: Option<f64>,
    /// What the keyboard left of it, when that was last told right.
    left: Option<f64>,
}

/// The last sample, and since when it has been so.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Still {
    sideways: bool,
    focused: bool,
    height: f64,
    since_ms: f64,
}

/// A part of the page's one judge of the keyboard ([`super::KeyboardTracker`]). It looks only at
/// a page as wide as the screen: no other one is turned with it. It is kept in memory alone.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct AfterTurn {
    /// Whether this is a browser of iOS. No other one is ever doubted.
    ios: bool,
    /// Whether the device was turned with its keyboard open.
    doubted: bool,
    upright: Seen,
    sideways: Seen,
    last: Option<Still>,
}

impl AfterTurn {
    pub(super) fn new(ios: bool) -> Self {
        Self {
            ios,
            ..Self::default()
        }
    }

    /// Takes a sample that is not zoomed, and says whether a keyboard is open of which the sizes
    /// say too little. `was_open` is whether one was open before the sample, and `left` the height
    /// that it leaves now, if the sizes do say that it is open.
    pub(super) fn hides_one(
        &mut self,
        sample: KeyboardSample,
        was_open: bool,
        left: Option<f64>,
    ) -> bool {
        let Some(screen) = sample.screen_height().filter(|_| self.ios) else {
            // What comes after a narrower page is no turn of what came before it.
            self.last = None;
            return false;
        };
        let now = Still {
            sideways: screen < sample.metrics.width,
            focused: sample.text_focused,
            height: sample.metrics.height,
            since_ms: sample.at_ms,
        };
        if let Some(last) = self.last {
            // The focus of the moment before counts as well: a turn may take it away.
            self.doubted |=
                was_open && last.sideways != now.sideways && (now.focused || last.focused);
        }
        self.learn(now, left);
        // Nobody has seen the page without a keyboard this way: the screen has to do.
        let whole = self.seen(now.sideways).whole.unwrap_or(screen);
        self.doubted && now.focused && whole - now.height > ROUNDING_PX
    }

    /// The height to give the page, where the keyboard covers more of it than the sample says and
    /// it is known how much. Unknown is also a page never seen without a keyboard this way.
    pub(super) fn height(&self, sample: KeyboardSample) -> Option<f64> {
        let screen = sample.screen_height()?;
        let height = sample.metrics.height;
        let Seen { whole, left } = self.seen(screen < sample.metrics.width);
        let missing = whole? - height;
        let too_little = missing > ROUNDING_PX && missing < KEYBOARD_OPEN_THRESHOLD_PX;
        left.filter(|left| self.doubted && sample.text_focused && too_little && *left < height)
    }

    pub(super) const fn on_ios(&self) -> bool {
        self.ios
    }

    /// Whether iOS may say too little of the keyboard.
    pub(super) const fn doubted(&self) -> bool {
        self.doubted
    }

    /// A real keyboard is there after all. Returns whether that is news.
    pub(super) fn trust(&mut self) -> bool {
        std::mem::take(&mut self.doubted)
    }

    const fn seen(&self, sideways: bool) -> Seen {
        if sideways {
            self.sideways
        } else {
            self.upright
        }
    }

    fn learn(&mut self, now: Still, left: Option<f64>) {
        let since_ms = match self.last {
            Some(last)
                if last.sideways == now.sideways
                    && last.focused == now.focused
                    && (last.height - now.height).abs() < ROUNDING_PX =>
            {
                last.since_ms
            }
            _ => now.since_ms,
        };
        self.last = Some(Still { since_ms, ..now });
        if now.since_ms - since_ms < STEADY_MS {
            return;
        }
        let seen = if now.sideways {
            &mut self.sideways
        } else {
            &mut self.upright
        };
        if !now.focused {
            // The browser's bars may come and go. But after the turn never less: iOS may still
            // take the strip for the keyboard off, which has gone. And nothing while it is there.
            if left.is_none() {
                let whole = seen.whole.filter(|_| self.doubted).unwrap_or(0.0);
                seen.whole = Some(whole.max(now.height));
            }
        } else if let Some(left) = left.filter(|left| *left >= LEAST_LEFT_PX)
            && seen
                .whole
                .is_none_or(|whole| whole - left >= KEYBOARD_OPEN_THRESHOLD_PX)
        {
            seen.left = Some(left);
        }
    }
}

#[cfg(test)]
mod tests;
