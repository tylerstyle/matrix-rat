//! One finger on the grid ([`TouchGesture`]). As long as it stays where it came down it is a tap
//! or, held for longer, a long press: the click with the right button, or a key of the key bar that
//! is held (`bar_hold.rs`). Once it has moved it is a swipe, which scrolls line by line; where it
//! leaves the screen quickly, the swipe goes on by itself (`glide.rs`). A finger that stops that aims
//! at nothing ([`TouchGesture::only_stops`]). A second finger is not looked at here (`pinch.rs`).
//!
//! [`TouchFor`] says who gets a tap or a long press: a key of the key bar and Send count only if
//! the finger came down on them, too.

use matrix_rat_engine::engine::{BarKey, Touched};

use super::{FLOAT_EPS, Grid, MAX_GLIDE_VELOCITY, MAX_SCROLL_STEPS, MOVE_TOLERANCE_PX};

/// How long a finger must stay still to count as a long press (right click).
pub const LONG_PRESS_MS: u64 = 500;
/// How long `Ctrl` or `Alt` on the key bar must be held to lock across keys (Termux-style).
pub const KEYBAR_LONG_PRESS_MS: u64 = 450;

/// Number of recent vertical touch samples kept for swipe release velocity.
const GLIDE_SAMPLE_COUNT: usize = 6;
/// Maximum age (ms) of touch samples included in release velocity calculation.
const GLIDE_SAMPLE_WINDOW_MS: f64 = 80.0;
/// Maximum pause (ms) between the last move and lift before swipe inertia is suppressed.
const GLIDE_PAUSE_CUTOFF_MS: f64 = 80.0;
/// Minimum finger release velocity (`px/ms`) required to launch swipe inertia glide.
pub const MIN_GLIDE_VELOCITY: f64 = 0.25;
/// Launch velocity gain applied to flicks once finger speed crosses [`MIN_GLIDE_VELOCITY`],
/// keeping 1:1 slow reading drags unchanged while letting quick flicks cover more ground.
pub const GLIDE_VELOCITY_GAIN: f64 = 1.5;

/// What a touch gesture asks the shell to deliver to the engine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TouchEffect {
    /// A short tap: left click (`Down` + `Up`) at `cell`.
    Tap { cell: (u16, u16) },
    /// A long press (held for [`LONG_PRESS_MS`] within [`MOVE_TOLERANCE_PX`]): right
    /// click (`Down` + `Up`) at `cell`, opening the context menu.
    LongPress { cell: (u16, u16) },
    /// A vertical swipe: exact signed `lines` (`+` down, `-` up) at `cell` (1:1 cell height).
    Swipe { lines: i16, cell: (u16, u16) },
    /// Swipe inertia glide started on lift with `velocity_px_per_ms` at `cell`.
    GlideStart {
        velocity_px_per_ms: f64,
        cell: (u16, u16),
    },
}

/// Whose a tap or a long press is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchFor {
    /// A key of the key bar, which the page presses itself.
    Key(BarKey),
    /// Send, which the page presses itself.
    Send,
    /// The app gets it as a click.
    App,
    /// Nobody's.
    Nothing,
}

impl TouchFor {
    /// The finger came down on `touched`, if that is known, and as it leaves `key` or Send (`send`)
    /// is at its place. What was drawn under the finger meanwhile was not aimed at: the message box
    /// may have come there, and Send would send what is written in it.
    pub fn new(touched: Option<&Touched>, key: Option<BarKey>, send: bool) -> Self {
        let (now, is) = match key {
            Some(key) => (Self::Key(key), Some(Touched::Key)),
            None if send => (Self::Send, Some(Touched::Send)),
            None => (Self::App, None),
        };
        let Some(touched) = touched else {
            return now;
        };
        let was = Some(touched).filter(|was| matches!(was, Touched::Key | Touched::Send));
        if was == is.as_ref() {
            now
        } else {
            Self::Nothing
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum TouchPhase {
    /// Finger down and still within [`MOVE_TOLERANCE_PX`] of start.
    Pending { generation: u64 },
    /// The same, and the finger has stopped what ran there by itself: it is for nothing else, unless
    /// it goes on as a swipe.
    Stopping,
    /// Long press already fired: ignore further movement and the final lift. (A key of the key
    /// bar has its own rules for both: `crate::bar_hold`.)
    LongPressed { generation: u64 },
    /// Moved at least [`MOVE_TOLERANCE_PX`]: vertical swipe scrolling, one step per cell
    /// height moved, with release-velocity tracking for inertia.
    Swiping { remainder_y: f64 },
}

#[derive(Debug, Clone, Copy)]
struct ActiveTouch {
    pointer: i32,
    start_x: f64,
    start_y: f64,
    last_y: f64,
    last_time_ms: f64,
    start_cell: (u16, u16),
    phase: TouchPhase,
    samples: [(f64, f64); GLIDE_SAMPLE_COUNT],
    sample_len: usize,
}

impl ActiveTouch {
    fn push_sample(&mut self, time_ms: f64, y: f64) {
        if !time_ms.is_finite() || !y.is_finite() {
            return;
        }
        if self.sample_len < GLIDE_SAMPLE_COUNT {
            self.samples[self.sample_len] = (time_ms, y);
            self.sample_len += 1;
        } else {
            self.samples.copy_within(1.., 0);
            self.samples[GLIDE_SAMPLE_COUNT - 1] = (time_ms, y);
        }
    }

    fn release_velocity(&self, up_time_ms: f64) -> Option<f64> {
        if !up_time_ms.is_finite() || !self.last_time_ms.is_finite() {
            return None;
        }
        let pause_ms = up_time_ms - self.last_time_ms;
        if pause_ms < 0.0 || pause_ms > GLIDE_PAUSE_CUTOFF_MS {
            return None;
        }
        let cutoff = up_time_ms - GLIDE_SAMPLE_WINDOW_MS;
        let mut first: Option<(f64, f64)> = None;
        let mut last: Option<(f64, f64)> = None;
        let mut count = 0usize;
        for &(t, y) in &self.samples[..self.sample_len] {
            if t >= cutoff && t <= up_time_ms {
                if first.is_none() {
                    first = Some((t, y));
                }
                last = Some((t, y));
                count += 1;
            }
        }
        if count < 2 {
            return None;
        }
        let (t0, y0) = first?;
        let (t1, y1) = last?;
        let dt = t1 - t0;
        if dt < 1.0 {
            return None;
        }
        let v = (y1 - y0) / dt;
        if !v.is_finite() || v.abs() < MIN_GLIDE_VELOCITY {
            return None;
        }
        Some((v * GLIDE_VELOCITY_GAIN).clamp(-MAX_GLIDE_VELOCITY, MAX_GLIDE_VELOCITY))
    }
}

/// Pure state machine for a single active touch pointer: tap, 500 ms long press, and
/// vertical swipe scrolling with release inertia. Any second finger while one is active
/// is ignored.
#[derive(Debug, Default)]
pub struct TouchGesture {
    active: Option<ActiveTouch>,
    next_generation: u64,
}

impl TouchGesture {
    /// Whether a touch pointer is currently tracked.
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Whether `pointer` is the currently tracked touch pointer.
    pub fn tracks(&self, pointer: i32) -> bool {
        self.active.is_some_and(|active| active.pointer == pointer)
    }

    /// Pointer ID of the currently tracked touch, if any.
    pub fn active_pointer(&self) -> Option<i32> {
        self.active.map(|active| active.pointer)
    }

    /// The touch that is down for longer than a tap, as [`Self::down`] numbered it, and where it
    /// came down. None once it has lifted, or whatever else has ended it.
    pub fn long_pressed(&self) -> Option<(u64, (f64, f64))> {
        let active = self.active?;
        let TouchPhase::LongPressed { generation } = active.phase else {
            return None;
        };
        Some((generation, (active.start_x, active.start_y)))
    }

    /// Clears any orphaned touch if a new primary touch pointer starts (`isPrimary: true`).
    pub fn reset_for_primary(&mut self, pointer: i32) {
        if self.active.is_some_and(|active| active.pointer != pointer) {
            self.active = None;
        }
    }

    /// Starts tracking a touch at `(x, y)` at `time_ms` inside `grid`. Returns the
    /// gesture's generation token for the 500 ms long-press timer, or `None` if another
    /// touch is already active or the point lies outside `grid`.
    pub fn down(&mut self, pointer: i32, x: f64, y: f64, time_ms: f64, grid: &Grid) -> Option<u64> {
        if self.active.is_some() {
            return None;
        }
        let start_cell = grid.cell_at(x, y)?;
        self.next_generation = self.next_generation.wrapping_add(1);
        let generation = self.next_generation;
        let mut active = ActiveTouch {
            pointer,
            start_x: x,
            start_y: y,
            last_y: y,
            last_time_ms: time_ms,
            start_cell,
            phase: TouchPhase::Pending { generation },
            samples: [(0.0, 0.0); GLIDE_SAMPLE_COUNT],
            sample_len: 0,
        };
        active.push_sample(time_ms, y);
        self.active = Some(active);
        Some(generation)
    }

    /// The finger that has just come down stops what was still running there after a swipe. Nobody can
    /// see in time what comes to lie under it, so it is no tap and no long press.
    pub fn only_stops(&mut self) {
        if let Some(active) = &mut self.active {
            active.phase = TouchPhase::Stopping;
        }
    }

    /// Called when the 500 ms long-press timer fires for `(pointer, generation)`.
    /// Emits [`TouchEffect::LongPress`] only if that exact touch is still pending.
    pub fn long_press(&mut self, pointer: i32, generation: u64) -> Option<TouchEffect> {
        let active = self.active.as_mut()?;
        if active.pointer != pointer {
            return None;
        }
        match active.phase {
            TouchPhase::Pending { generation: g } if g == generation => {
                active.phase = TouchPhase::LongPressed { generation };
                Some(TouchEffect::LongPress {
                    cell: active.start_cell,
                })
            }
            TouchPhase::Pending { .. }
            | TouchPhase::Stopping
            | TouchPhase::LongPressed { .. }
            | TouchPhase::Swiping { .. } => None,
        }
    }

    /// Tracks movement of the active touch. Staying within [`MOVE_TOLERANCE_PX`] keeps a
    /// pending tap / long press alive; moving further cancels it and emits one scroll
    /// event per cell height moved (natural scrolling: finger down scrolls up, finger up
    /// scrolls down).
    pub fn move_to(
        &mut self,
        pointer: i32,
        x: f64,
        y: f64,
        time_ms: f64,
        grid: &Grid,
    ) -> Option<TouchEffect> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let active = self.active.as_mut()?;
        if active.pointer != pointer {
            return None;
        }
        let (dy, mut remainder_y) = match active.phase {
            TouchPhase::LongPressed { .. } => return None,
            TouchPhase::Pending { .. } | TouchPhase::Stopping => {
                let dx = x - active.start_x;
                let dy_start = y - active.start_y;
                if dx.hypot(dy_start) < MOVE_TOLERANCE_PX {
                    active.last_time_ms = time_ms;
                    active.push_sample(time_ms, y);
                    return None;
                }
                active.last_y = y;
                active.last_time_ms = time_ms;
                active.push_sample(time_ms, y);
                (dy_start, 0.0)
            }
            TouchPhase::Swiping { remainder_y } => {
                let dy = y - active.last_y;
                active.last_y = y;
                active.last_time_ms = time_ms;
                active.push_sample(time_ms, y);
                (dy, remainder_y)
            }
        };

        if !dy.is_finite() {
            return None;
        }
        if dy != 0.0 && remainder_y != 0.0 && (remainder_y > 0.0) != (dy > 0.0) {
            remainder_y = 0.0;
        }
        remainder_y += dy;

        let effect = if grid.cell_height > 0.0 && grid.cell_height.is_finite() {
            let whole = (remainder_y.abs() / grid.cell_height + FLOAT_EPS).floor();
            if whole >= 1.0 {
                let sign = remainder_y.signum();
                remainder_y -= sign * whole * grid.cell_height;
                if remainder_y.abs() < FLOAT_EPS * grid.cell_height {
                    remainder_y = 0.0;
                }
                let mag = (whole as i16).clamp(1, MAX_SCROLL_STEPS);
                // Natural scrolling: dragging the finger down reveals older content
                // above (negative lines); dragging up reveals newer content below (+lines).
                let lines = if sign > 0.0 { -mag } else { mag };
                // Keep scrolling the pane where the swipe began even if the finger drifts
                // into the composer or across the sidebar border.
                Some(TouchEffect::Swipe {
                    lines,
                    cell: active.start_cell,
                })
            } else {
                None
            }
        } else {
            None
        };

        active.phase = TouchPhase::Swiping { remainder_y };
        effect
    }

    /// Ends the active touch. Emits [`TouchEffect::Tap`] if it neither moved into a swipe
    /// nor already triggered a long press, or [`TouchEffect::GlideStart`] if a swipe was
    /// released with enough velocity without pausing.
    pub fn up(&mut self, pointer: i32, time_ms: f64) -> Option<TouchEffect> {
        if !self.tracks(pointer) {
            return None;
        }
        let active = self.active.take()?;
        match active.phase {
            TouchPhase::Pending { .. } => Some(TouchEffect::Tap {
                cell: active.start_cell,
            }),
            TouchPhase::Stopping | TouchPhase::LongPressed { .. } => None,
            TouchPhase::Swiping { .. } => {
                active
                    .release_velocity(time_ms)
                    .map(|velocity_px_per_ms| TouchEffect::GlideStart {
                        velocity_px_per_ms,
                        cell: active.start_cell,
                    })
            }
        }
    }

    /// Cancels the active touch (e.g. `pointercancel` when pinch-zoom takes over).
    pub fn cancel(&mut self, pointer: i32) -> bool {
        if self.tracks(pointer) {
            self.active = None;
            true
        } else {
            false
        }
    }

    /// Drops any active touch (e.g. window blur, hidden tab, or lost pointer capture).
    pub fn clear(&mut self) {
        self.active = None;
    }
}

#[cfg(test)]
mod tests;
