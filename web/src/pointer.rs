//! The mouse, wheel and touch on the grid: the cell under a point, the buttons, the wheel
//! (pixel, line and page modes brought to lines) and touch gestures (tap, long press,
//! vertical swipe) (docs/developers/WEB-PHASE-2.md §2, "Keys and mouse").

use matrix_rat_engine::engine::{BarKey, KeyModifiers, MouseButton, Touched};

/// `WheelEvent.DOM_DELTA_PIXEL`: `deltaY` is in CSS pixels.
pub const DELTA_PIXEL: u32 = 0;
/// `WheelEvent.DOM_DELTA_LINE`: `deltaY` is in lines.
pub const DELTA_LINE: u32 = 1;
/// `WheelEvent.DOM_DELTA_PAGE`: `deltaY` is in pages (grid height).
pub const DELTA_PAGE: u32 = 2;

/// How long a finger must stay still to count as a long press (right click).
pub const LONG_PRESS_MS: u64 = 500;
/// How long `Ctrl` or `Alt` on the key bar must be held to lock across keys (Termux-style).
pub const KEYBAR_LONG_PRESS_MS: u64 = 450;
/// Maximum finger travel (CSS pixels) before a touch stops being a tap / long press and
/// becomes a swipe.
pub const MOVE_TOLERANCE_PX: f64 = 10.0;

/// Maximum scroll lines emitted from one wheel or touch-move event.
const MAX_SCROLL_STEPS: i16 = 24;
/// Desktop mouse-wheel / trackpad gain multiplier (`1.0` = ~5 rows per 100 px Chromium
/// notch, 3 rows per Firefox line-mode notch; single tunable constant, no Settings bloat).
pub const WHEEL_GAIN: f64 = 1.0;
/// Idle pause (`ms`) after which [`WheelScroll`] resets any leftover fractional pixel
/// remainder so the next scroll gesture starts cleanly.
pub const WHEEL_PAUSE_MS: f64 = 250.0;
/// How far above or left of a cell a point still counts as in it, in CSS pixels. What is measured of
/// the grid is a little off in its last digits, times the number of rows, and on a phone a finger is
/// often exactly on a border: both lie on whole pixels of its finer screen.
const BORDER_PX: f64 = 0.01;
/// Rounding tolerance when turning accumulated fractional lines into whole steps so exact
/// multiples like `-100/18 - 8/18` do not fall short of `1.0` due to binary float rounding.
const FLOAT_EPS: f64 = 1e-9;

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
/// Maximum launch velocity (`px/ms`) for swipe inertia glide.
pub const MAX_GLIDE_VELOCITY: f64 = 7.5;
/// Exponential decay time constant (`ms`) for swipe inertia glide.
pub const GLIDE_TAU_MS: f64 = 400.0;
/// Velocity (`px/ms`) below which swipe inertia glide stops.
pub const GLIDE_STOP_VELOCITY: f64 = 0.05;
/// Maximum per-tick frame delta (`ms`) integrated by [`ScrollGlide::step`].
const GLIDE_MAX_DT_MS: f64 = 64.0;

/// Minimum span (`px`) between two touch pointers before a pinch-to-resize locks on.
pub const MIN_PINCH_SPAN_PX: f64 = 20.0;
/// Hysteresis ratio (`1.12` / `1 / 1.12`) for stepping browser text size during a pinch.
pub const PINCH_STEP_RATIO: f64 = 1.12;

/// Where the grid is on the page and how it is cut, in CSS pixels: its top left corner
/// (that of `#term`, where ratzilla puts it), a cell's size as ratzilla measured it, and
/// the columns and rows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    pub left: f64,
    pub top: f64,
    pub cell_width: f64,
    pub cell_height: f64,
    pub columns: u16,
    pub rows: u16,
}

impl Grid {
    /// The cell under a point: column and row. `None` beside the grid (the strip of
    /// less than a cell that is left over at its right and bottom) and while it has no
    /// size.
    pub fn cell_at(&self, x: f64, y: f64) -> Option<(u16, u16)> {
        let (column, row) = self.cell_coordinates(x, y)?;
        let inside = (0.0..f64::from(self.columns)).contains(&column)
            && (0.0..f64::from(self.rows)).contains(&row);
        inside.then_some((column as u16, row as u16))
    }

    /// The cell nearest to a point: a drag that leaves the grid goes on along its edge.
    pub fn cell_near(&self, x: f64, y: f64) -> Option<(u16, u16)> {
        let (column, row) = self.cell_coordinates(x, y)?;
        let clamp = |at: f64, count: u16| at.clamp(0.0, f64::from(count - 1)) as u16;
        Some((clamp(column, self.columns), clamp(row, self.rows)))
    }

    /// A point's column and row, whole numbers, unbounded. `None` while the grid has no
    /// size.
    fn cell_coordinates(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let measured = self.left.is_finite()
            && self.top.is_finite()
            && self.cell_width.is_finite()
            && self.cell_height.is_finite()
            && self.cell_width > 0.0
            && self.cell_height > 0.0;
        if !measured || self.columns == 0 || self.rows == 0 || !x.is_finite() || !y.is_finite() {
            return None;
        }
        Some((
            ((x - self.left + BORDER_PX) / self.cell_width).floor(),
            ((y - self.top + BORDER_PX) / self.cell_height).floor(),
        ))
    }
}

/// The engine's button for a pointer event's `button`: 0 the main (left), 1 the middle,
/// 2 the secondary (right). The back and forward buttons stay the browser's.
pub fn button(button: i16) -> Option<MouseButton> {
    match button {
        0 => Some(MouseButton::Left),
        1 => Some(MouseButton::Middle),
        2 => Some(MouseButton::Right),
        _ => None,
    }
}

/// The modifiers held with a click.
pub fn modifiers(shift: bool, ctrl: bool, alt: bool) -> KeyModifiers {
    let mut held = KeyModifiers::NONE;
    for (on, flag) in [
        (shift, KeyModifiers::SHIFT),
        (ctrl, KeyModifiers::CONTROL),
        (alt, KeyModifiers::ALT),
    ] {
        if on {
            held |= flag;
        }
    }
    held
}

/// Brings a wheel event's `deltaY` and `deltaMode` (pixel, line, page) to lines on
/// `grid`. Positive is down (`ScrollDown`), negative is up (`ScrollUp`).
pub fn wheel_lines(delta_y: f64, delta_mode: u32, grid: &Grid) -> f64 {
    if !delta_y.is_finite() || delta_y == 0.0 {
        return 0.0;
    }
    match delta_mode {
        DELTA_PIXEL => {
            if grid.cell_height > 0.0 && grid.cell_height.is_finite() {
                delta_y / grid.cell_height
            } else {
                0.0
            }
        }
        DELTA_LINE => delta_y,
        DELTA_PAGE => {
            if grid.rows > 0 {
                delta_y * f64::from(grid.rows)
            } else {
                0.0
            }
        }
        _ => delta_y.signum(),
    }
}

/// Accumulates fractional wheel motion (e.g. trackpad pixel deltas smaller than a cell)
/// into whole signed line scroll steps (`+` down, `-` up), resetting leftover fractions on
/// reversal, idle pause (> [`WHEEL_PAUSE_MS`]), or pane change.
#[derive(Debug, Default, Clone, Copy)]
pub struct WheelScroll {
    remainder: f64,
    last_ms: Option<f64>,
    last_pane: u8,
}

impl WheelScroll {
    /// Feeds one wheel event and returns signed lines to scroll (`+` down, `-` up),
    /// if at least one whole line was accumulated.
    pub fn feed(
        &mut self,
        delta_y: f64,
        delta_mode: u32,
        now_ms: f64,
        pane_key: u8,
        grid: &Grid,
    ) -> Option<i16> {
        let lines = wheel_lines(delta_y, delta_mode, grid) * WHEEL_GAIN;
        if !lines.is_finite() || lines == 0.0 {
            return None;
        }
        let paused = now_ms.is_finite()
            && self
                .last_ms
                .is_some_and(|prev| now_ms - prev > WHEEL_PAUSE_MS || now_ms < prev);
        if paused || pane_key != self.last_pane {
            self.remainder = 0.0;
        }
        if now_ms.is_finite() {
            self.last_ms = Some(now_ms);
        }
        self.last_pane = pane_key;
        if self.remainder != 0.0 && (self.remainder > 0.0) != (lines > 0.0) {
            self.remainder = 0.0;
        }
        self.remainder += lines;
        let whole = (self.remainder.abs() + FLOAT_EPS).floor();
        if whole < 1.0 {
            return None;
        }
        let sign = self.remainder.signum();
        self.remainder -= sign * whole;
        if self.remainder.abs() < FLOAT_EPS {
            self.remainder = 0.0;
        }
        let mag = (whole as i16).clamp(1, MAX_SCROLL_STEPS);
        Some(if sign > 0.0 { mag } else { -mag })
    }
}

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
            TouchPhase::Pending { .. } => {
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
            TouchPhase::LongPressed { .. } => None,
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

/// Pure exponential-decay inertia state machine for touch swipe scrolling.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct ScrollGlide {
    active: bool,
    velocity: f64,
    remainder: f64,
    cell: (u16, u16),
    last_ms: f64,
}

impl ScrollGlide {
    /// Whether an inertia glide is currently running.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Launches a glide from `velocity_px_per_ms` at `cell` starting at `now_ms`.
    pub fn start(&mut self, velocity_px_per_ms: f64, cell: (u16, u16), now_ms: f64) {
        if !velocity_px_per_ms.is_finite()
            || !now_ms.is_finite()
            || velocity_px_per_ms.abs() < GLIDE_STOP_VELOCITY
        {
            self.cancel();
            return;
        }
        self.active = true;
        self.velocity = velocity_px_per_ms.clamp(-MAX_GLIDE_VELOCITY, MAX_GLIDE_VELOCITY);
        self.remainder = 0.0;
        self.cell = cell;
        self.last_ms = now_ms;
    }

    /// Stops any active glide immediately.
    pub fn cancel(&mut self) {
        self.active = false;
        self.velocity = 0.0;
        self.remainder = 0.0;
    }

    /// Advances the glide to `now_ms` and returns any signed whole-line scroll delta
    /// (`+` down, `-` up) for `cell_height`, stopping once velocity decays below
    /// [`GLIDE_STOP_VELOCITY`].
    pub fn step(&mut self, now_ms: f64, cell_height: f64) -> Option<(i16, (u16, u16))> {
        if !self.active {
            return None;
        }
        if !now_ms.is_finite() || !cell_height.is_finite() || cell_height <= 0.0 {
            self.cancel();
            return None;
        }
        let dt = (now_ms - self.last_ms).clamp(0.0, GLIDE_MAX_DT_MS);
        self.last_ms = now_ms;
        if dt == 0.0 {
            return None;
        }
        let dy = self.velocity * dt;
        self.velocity *= (-dt / GLIDE_TAU_MS).exp();
        if !self.velocity.is_finite() || self.velocity.abs() < GLIDE_STOP_VELOCITY {
            self.active = false;
            self.velocity = 0.0;
        }
        if !dy.is_finite() || dy == 0.0 {
            return None;
        }
        if self.remainder != 0.0 && (self.remainder > 0.0) != (dy > 0.0) {
            self.remainder = 0.0;
        }
        self.remainder += dy;
        let whole = (self.remainder.abs() / cell_height + FLOAT_EPS).floor();
        if whole < 1.0 {
            return None;
        }
        let sign = self.remainder.signum();
        self.remainder -= sign * whole * cell_height;
        if self.remainder.abs() < FLOAT_EPS * cell_height {
            self.remainder = 0.0;
        }
        let mag = (whole as i16).clamp(1, MAX_SCROLL_STEPS);
        let lines = if sign > 0.0 { -mag } else { mag };
        Some((lines, self.cell))
    }
}

/// Outcome of feeding a touch `pointerdown` into [`PinchZoom`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinchStart {
    /// Single touch or viewer open: no two-finger pinch started.
    None,
    /// Second touch arrived while `!viewer_open`: cancel any single-touch gesture or glide.
    Started,
}

/// Pure two-pointer / Safari-gesture pinch state machine for resizing browser text size
/// with hysteresis and cooldown until all touch pointers lift.
#[derive(Debug, Default)]
pub struct PinchZoom {
    touches: Vec<(i32, f64, f64)>,
    anchor_distance: Option<f64>,
    cooldown: bool,
    anchor_scale: Option<f64>,
    safari_active: bool,
}

impl PinchZoom {
    /// Number of currently down touch pointers tracked.
    pub fn touch_count(&self) -> usize {
        self.touches.len()
    }

    /// Whether a two-finger pinch is actively resizing.
    pub fn is_pinching(&self) -> bool {
        (self.touches.len() == 2 && self.anchor_distance.is_some()) || self.safari_active
    }

    /// Whether single-touch gestures (tap, long press, swipe, glide) must stay suppressed
    /// because a pinch is active or one finger lifted while another finger is still down.
    pub fn blocks_single_touch(&self) -> bool {
        self.is_pinching() || self.cooldown
    }

    /// Records a touch `pointerdown`. When the second touch arrives with `!viewer_open`,
    /// enters pinch cooldown and returns [`PinchStart::Started`] so the caller cancels
    /// any pending tap, long press, swipe, or active [`ScrollGlide`].
    pub fn down(&mut self, pointer: i32, x: f64, y: f64, viewer_open: bool) -> PinchStart {
        if !x.is_finite() || !y.is_finite() {
            return PinchStart::None;
        }
        if let Some(entry) = self.touches.iter_mut().find(|t| t.0 == pointer) {
            entry.1 = x;
            entry.2 = y;
        } else {
            self.touches.push((pointer, x, y));
        }
        if viewer_open {
            return PinchStart::None;
        }
        if self.touches.len() >= 2 {
            let was_blocked = self.cooldown || self.anchor_distance.is_some();
            self.cooldown = true;
            if self.touches.len() == 2 {
                let span = self.current_span();
                self.anchor_distance = span.filter(|&d| d >= MIN_PINCH_SPAN_PX);
            } else {
                self.anchor_distance = None;
            }
            if !was_blocked {
                return PinchStart::Started;
            }
        }
        PinchStart::None
    }

    /// Updates a touch pointer during `pointermove`, returning `-1`, `0`, or `+1` px
    /// text-size steps with [`PINCH_STEP_RATIO`] hysteresis.
    pub fn move_to(&mut self, pointer: i32, x: f64, y: f64, viewer_open: bool) -> i8 {
        if !x.is_finite() || !y.is_finite() {
            return 0;
        }
        if let Some(entry) = self.touches.iter_mut().find(|t| t.0 == pointer) {
            entry.1 = x;
            entry.2 = y;
        } else {
            return 0;
        }
        if viewer_open || self.safari_active || self.touches.len() != 2 {
            return 0;
        }
        let Some(current) = self.current_span() else {
            return 0;
        };
        if current < MIN_PINCH_SPAN_PX {
            return 0;
        }
        let Some(anchor) = self.anchor_distance else {
            self.anchor_distance = Some(current);
            return 0;
        };
        let ratio = current / anchor;
        if ratio >= PINCH_STEP_RATIO {
            self.anchor_distance = Some(current);
            1
        } else if ratio <= 1.0 / PINCH_STEP_RATIO {
            self.anchor_distance = Some(current);
            -1
        } else {
            0
        }
    }

    /// Ends or cancels a touch pointer. Keeps single-touch gestures suppressed until the
    /// active touch count returns to zero.
    pub fn up(&mut self, pointer: i32) {
        self.touches.retain(|t| t.0 != pointer);
        if self.touches.len() < 2 {
            self.anchor_distance = None;
        }
        if self.touches.is_empty() {
            self.cooldown = false;
        }
    }

    /// Resets any stale pinch state when a new primary touch contact starts (`isPrimary: true`),
    /// keeping only an entry for `pointer` if one exists.
    pub fn reset_for_primary(&mut self, pointer: i32) {
        self.touches.retain(|t| t.0 == pointer);
        self.anchor_distance = None;
        self.anchor_scale = None;
        self.safari_active = false;
        self.cooldown = false;
    }

    /// Reconciles pinch state when native `TouchEvent.touches.length == 0`.
    pub fn sync_no_active_touches(&mut self) {
        self.clear();
    }

    /// Starts an iOS Safari `gesturestart` pinch sequence (unless `viewer_open`).
    pub fn start_scale(&mut self, viewer_open: bool) {
        if viewer_open {
            return;
        }
        self.anchor_distance = None;
        self.anchor_scale = Some(1.0);
        self.safari_active = true;
        self.cooldown = true;
    }

    /// Feeds `event.scale` from iOS Safari `gesturechange`, returning `-1`, `0`, or `+1`
    /// with the same [`PINCH_STEP_RATIO`] hysteresis.
    pub fn feed_scale(&mut self, scale: f64, viewer_open: bool) -> i8 {
        if viewer_open || !scale.is_finite() || scale <= 0.0 {
            return 0;
        }
        let anchor = self.anchor_scale.get_or_insert(1.0);
        let ratio = scale / *anchor;
        if ratio >= PINCH_STEP_RATIO {
            *anchor = scale;
            1
        } else if ratio <= 1.0 / PINCH_STEP_RATIO {
            *anchor = scale;
            -1
        } else {
            0
        }
    }

    /// Ends an iOS Safari `gestureend` pinch sequence.
    ///
    /// Clears all touch entries and cooldown unconditionally so a dropped `pointerup` /
    /// `pointercancel` on iOS WebKit (e.g. when `reset_grid()` replaces `<span>` targets)
    /// never locks single-touch input until reload. Safe because `TouchGesture::active`
    /// was already cleared on `gesturestart`.
    pub fn end_scale(&mut self) {
        self.touches.clear();
        self.anchor_distance = None;
        self.anchor_scale = None;
        self.safari_active = false;
        self.cooldown = false;
    }

    /// Clears all touch and Safari gesture tracking (e.g. blur / hidden tab).
    pub fn clear(&mut self) {
        self.touches.clear();
        self.anchor_distance = None;
        self.cooldown = false;
        self.anchor_scale = None;
        self.safari_active = false;
    }

    fn current_span(&self) -> Option<f64> {
        if self.touches.len() != 2 {
            return None;
        }
        let dx = self.touches[1].1 - self.touches[0].1;
        let dy = self.touches[1].2 - self.touches[0].2;
        let span = dx.hypot(dy);
        span.is_finite().then_some(span)
    }
}

/// Minimum zoom scale inside the picture viewer (`1.0x`).
pub const VIEWER_ZOOM_MIN: f64 = 1.0;

/// Updates `last_id` for the picture viewer and returns `true` when [`ViewerZoom`] should
/// reset (when the viewer closed or switched to a different picture ID).
///
/// When `viewer_open` is `true` and `active_id` is `None` (for example, Command Palette
/// or Help opened over the viewer and temporarily hid its placement), keeps `*last_id`
/// unchanged and returns `false` so zoom and pan survive the popup.
pub fn sync_viewer_zoom_id(
    last_id: &mut Option<u64>,
    viewer_open: bool,
    active_id: Option<u64>,
) -> bool {
    if !viewer_open {
        *last_id = None;
        return true;
    }
    if let Some(id) = active_id {
        let switched = last_id.is_some_and(|prev| prev != id);
        *last_id = Some(id);
        return switched;
    }
    false
}
/// Updates `last_gen` for the picture viewer and returns `true` when [`ViewerZoom`] should
/// reset (when the viewer closed or switched to a different viewer entry generation, even
/// while the next entry is still loading). Preserves zoom while covered by Palette or Help
/// because `viewer_gen` stays `Some(same_gen)`.
pub fn sync_viewer_zoom_generation(
    last_gen: &mut Option<u64>,
    viewer_open: bool,
    viewer_gen: Option<u64>,
) -> bool {
    if !viewer_open {
        *last_gen = None;
        return true;
    }
    if let Some(gen_id) = viewer_gen {
        let switched = last_gen.is_some_and(|prev| prev != gen_id);
        *last_gen = Some(gen_id);
        return switched;
    }
    false
}
/// Updates the viewer's last entry generation and picture and returns `true` when
/// [`ViewerZoom`] should reset: the viewer closed, stepped to another entry (at once, while
/// its picture still loads), or showed another picture within one entry. The first picture
/// of an entry stepped to is no further switch: the step reset the zoom already, and a
/// swipe begun while that picture loaded (a quick swipe back) must not be cut off by it.
pub fn sync_viewer_zoom(
    last_gen: &mut Option<u64>,
    last_id: &mut Option<u64>,
    viewer_open: bool,
    viewer_gen: Option<u64>,
    active_id: Option<u64>,
) -> bool {
    let stepped = sync_viewer_zoom_generation(last_gen, viewer_open, viewer_gen);
    if stepped {
        *last_id = None;
    }
    let switched = sync_viewer_zoom_id(last_id, viewer_open, active_id);
    stepped || switched
}
/// Maximum zoom scale inside the picture viewer (`5.0x`).
pub const VIEWER_ZOOM_MAX: f64 = 5.0;
/// Zoom scale at or below which the viewer snaps cleanly back to `1.0x` centered.
pub const VIEWER_ZOOM_SNAP: f64 = 1.01;
/// Minimum horizontal travel (CSS px) for a 1-finger swipe in the picture viewer at `1.0x`.
pub const VIEWER_SWIPE_MIN_PX: f64 = 48.0;
/// Minimum `|dx| / |dy|` dominance ratio for a 1-finger viewer swipe at `1.0x` zoom so
/// vertical or diagonal drags never trigger a picture step.
pub const VIEWER_SWIPE_RATIO: f64 = 1.5;

/// Horizontal swipe direction classified inside the picture viewer at `1.0x` zoom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerSwipe {
    /// Finger swiped right (`dx > 0`, pulling the older picture into view) -> step older (`←`).
    Older,
    /// Finger swiped left (`dx < 0`, pushing toward the newer picture) -> step newer (`→`).
    Newer,
}

/// Pure classifier for a completed 1-finger touch drag `(dx, dy)` at `1.0x` zoom inside
/// the picture viewer.
pub fn classify_viewer_swipe(dx: f64, dy: f64) -> Option<ViewerSwipe> {
    if !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    if dx.abs() < VIEWER_SWIPE_MIN_PX || dx.abs() < dy.abs() * VIEWER_SWIPE_RATIO {
        return None;
    }
    if dx > 0.0 {
        Some(ViewerSwipe::Older)
    } else {
        Some(ViewerSwipe::Newer)
    }
}

/// Result of lifting a touch pointer inside the picture viewer ([`ViewerZoom::up`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewerUp {
    /// True when that pointer was performing a zoomed 1-finger pan or a 1x drag past tap
    /// tolerance, so lifting it must never emit a stray tap.
    pub suppress_tap: bool,
    /// Horizontal step to perform when a clean 1-finger swipe completed at `1.0x` zoom.
    pub swipe: Option<ViewerSwipe>,
}

#[derive(Debug, Clone, Copy)]
struct ViewerSwipeTouch {
    pointer: i32,
    start_x: f64,
    start_y: f64,
    last_x: f64,
    last_y: f64,
    moved: bool,
}

#[derive(Debug, Clone, Copy)]
struct ViewerPinchAnchor {
    start_dist: f64,
    start_scale: f64,
    start_pan_x: f64,
    start_pan_y: f64,
    start_mid_x: f64,
    start_mid_y: f64,
}

#[derive(Debug, Clone, Copy)]
struct ViewerSafariAnchor {
    start_scale: f64,
    start_pan_x: f64,
    start_pan_y: f64,
    start_x: f64,
    start_y: f64,
}

#[derive(Debug, Clone, Copy)]
struct ViewerPanTouch {
    pointer: i32,
    start_x: f64,
    start_y: f64,
    last_x: f64,
    last_y: f64,
    panning: bool,
}

/// Viewer box geometry in CSS pixels plus the `1.0x` aspect-fitted picture dimensions
/// inside it so pan clamping stops at the picture's actual edges instead of letting
/// letterboxed images pan off-screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewerBox {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub fit_width: f64,
    pub fit_height: f64,
}

impl ViewerBox {
    /// Creates a viewer box whose fitted image spans the full box (fallback before the
    /// bitmap's dimensions are known).
    pub fn from_rect(left: f64, top: f64, width: f64, height: f64) -> Self {
        let width = width.max(1.0);
        let height = height.max(1.0);
        Self {
            left,
            top,
            width,
            height,
            fit_width: width,
            fit_height: height,
        }
    }

    /// Computes the `1.0x` aspect-fitted image size inside `(self.width, self.height)` from
    /// source pixel dimensions `(src_w, src_h)`.
    pub fn with_image_size(mut self, src_w: u32, src_h: u32) -> Self {
        if src_w > 0 && src_h > 0 {
            let sw = f64::from(src_w);
            let sh = f64::from(src_h);
            let fit = (self.width / sw).min(self.height / sh);
            if fit.is_finite() && fit > 0.0 {
                self.fit_width = sw * fit;
                self.fit_height = sh * fit;
            }
        }
        self
    }
}

/// Result of feeding a touch `pointermove` into [`ViewerZoom`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewerMove {
    /// Whether `(scale, pan_x, pan_y)` changed and the viewer canvas should repaint.
    pub changed: bool,
    /// True on the exact move that transitioned a zoomed 1-finger touch into panning
    /// (caller clears any pending tap in [`TouchGesture`]).
    pub started_pan: bool,
    /// True on the exact move that transitioned an unzoomed (`1.0x`) 1-finger touch past
    /// tap tolerance into a viewer swipe/drag (caller clears any pending tap/long-press).
    pub started_swipe: bool,
}

/// Pure two-pointer / Safari-gesture pinch-and-pan state machine for zooming the picture
/// inside the full-screen viewer (`1.0x..=5.0x`) without ever zooming the whole browser page,
/// plus 1-finger horizontal swipe classification strictly at `1.0x` zoom.
#[derive(Debug, Clone)]
pub struct ViewerZoom {
    scale: f64,
    pan_x: f64,
    pan_y: f64,
    touches: Vec<(i32, f64, f64)>,
    pinch_anchor: Option<ViewerPinchAnchor>,
    safari_anchor: Option<ViewerSafariAnchor>,
    safari_active: bool,
    cooldown: bool,
    pan_touch: Option<ViewerPanTouch>,
    swipe_touch: Option<ViewerSwipeTouch>,
}

impl Default for ViewerZoom {
    fn default() -> Self {
        Self {
            scale: VIEWER_ZOOM_MIN,
            pan_x: 0.0,
            pan_y: 0.0,
            touches: Vec::new(),
            pinch_anchor: None,
            safari_anchor: None,
            safari_active: false,
            cooldown: false,
            pan_touch: None,
            swipe_touch: None,
        }
    }
}

impl ViewerZoom {
    pub fn scale(&self) -> f64 {
        self.scale
    }

    pub fn pan_css(&self) -> (f64, f64) {
        (self.pan_x, self.pan_y)
    }

    pub fn is_zoomed(&self) -> bool {
        self.scale > VIEWER_ZOOM_SNAP
    }

    pub fn transform(&self) -> crate::pictures::ViewerTransform {
        crate::pictures::ViewerTransform {
            scale: self.scale,
            pan_x_css: self.pan_x,
            pan_y_css: self.pan_y,
        }
    }

    pub fn touch_count(&self) -> usize {
        self.touches.len()
    }

    pub fn is_panning(&self) -> bool {
        self.pan_touch.is_some_and(|p| p.panning)
    }

    pub fn is_swiping(&self) -> bool {
        self.swipe_touch.is_some_and(|s| s.moved)
    }

    pub fn is_pinching(&self) -> bool {
        (self.touches.len() >= 2 && self.pinch_anchor.is_some()) || self.safari_active
    }

    /// Whether single-touch tap/long-press must remain suppressed (active 2-finger pinch,
    /// post-pinch cooldown while another finger is still down, active zoomed 1-finger pan,
    /// or active 1x viewer drag/swipe).
    pub fn blocks_single_touch(&self) -> bool {
        self.is_pinching() || self.cooldown || self.is_panning() || self.is_swiping()
    }

    /// Resets zoom to `1.0x` centered and clears all active gesture state (on viewer close
    /// or image switch).
    pub fn reset(&mut self) {
        self.scale = VIEWER_ZOOM_MIN;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.clear_gesture();
    }

    /// Clears active touch/pinch/pan/swipe gesture tracking while preserving current zoom/pan.
    pub fn clear_gesture(&mut self) {
        self.touches.clear();
        self.pinch_anchor = None;
        self.safari_anchor = None;
        self.safari_active = false;
        self.cooldown = false;
        self.pan_touch = None;
        self.swipe_touch = None;
    }

    /// Clears any orphaned touch/cooldown state when a new primary touch contact starts.
    pub fn reset_for_primary(&mut self, pointer: i32) {
        self.touches.retain(|t| t.0 == pointer);
        self.pinch_anchor = None;
        self.safari_anchor = None;
        self.safari_active = false;
        self.cooldown = false;
        if self.pan_touch.is_some_and(|p| p.pointer != pointer) {
            self.pan_touch = None;
        }
        if self.swipe_touch.is_some_and(|s| s.pointer != pointer) {
            self.swipe_touch = None;
        }
    }

    /// Reconciles active touches when native `TouchEvent.touches.length == 0`.
    pub fn sync_no_active_touches(&mut self) {
        self.clear_gesture();
    }

    /// A finger comes down while the picture viewer is open: the `first` one on the screen or a
    /// further one, `on_a_key` of the key bar, which stays below the picture, or beside it. The
    /// first one decides whose they all are. On a key it is for that key until it lifts, wherever
    /// it goes: the picture does not move with it, and no other one comes. A further one then only
    /// ends what the first one did there ([`PinchStart::Started`]), and is nobody's.
    pub fn finger_down(
        &mut self,
        pointer: i32,
        (x, y): (f64, f64),
        first: bool,
        on_a_key: bool,
        box_rect: ViewerBox,
    ) -> PinchStart {
        if first && on_a_key {
            self.clear_gesture();
            PinchStart::None
        } else if first || !self.touches.is_empty() {
            self.down(pointer, x, y, box_rect)
        } else {
            PinchStart::Started
        }
    }

    /// Records a touch `pointerdown` while the picture viewer is open.
    fn down(&mut self, pointer: i32, x: f64, y: f64, _box_rect: ViewerBox) -> PinchStart {
        if !x.is_finite() || !y.is_finite() {
            return PinchStart::None;
        }
        if let Some(entry) = self.touches.iter_mut().find(|t| t.0 == pointer) {
            entry.1 = x;
            entry.2 = y;
        } else {
            self.touches.push((pointer, x, y));
        }
        if self.touches.len() == 1 {
            if !self.cooldown && !self.safari_active {
                if self.is_zoomed() {
                    self.swipe_touch = None;
                    self.pan_touch = Some(ViewerPanTouch {
                        pointer,
                        start_x: x,
                        start_y: y,
                        last_x: x,
                        last_y: y,
                        panning: false,
                    });
                } else {
                    self.pan_touch = None;
                    self.swipe_touch = Some(ViewerSwipeTouch {
                        pointer,
                        start_x: x,
                        start_y: y,
                        last_x: x,
                        last_y: y,
                        moved: false,
                    });
                }
            }
            return PinchStart::None;
        }
        self.pan_touch = None;
        self.swipe_touch = None;
        let was_blocked = self.cooldown || self.pinch_anchor.is_some();
        self.cooldown = true;
        if self.touches.len() == 2 {
            self.pinch_anchor = self.current_pair().and_then(|(dist, mid_x, mid_y)| {
                (dist >= MIN_PINCH_SPAN_PX).then_some(ViewerPinchAnchor {
                    start_dist: dist,
                    start_scale: self.scale,
                    start_pan_x: self.pan_x,
                    start_pan_y: self.pan_y,
                    start_mid_x: mid_x,
                    start_mid_y: mid_y,
                })
            });
        } else {
            self.pinch_anchor = None;
        }
        if !was_blocked {
            PinchStart::Started
        } else {
            PinchStart::None
        }
    }

    /// Updates a touch pointer during `pointermove` while the picture viewer is open.
    pub fn move_to(&mut self, pointer: i32, x: f64, y: f64, box_rect: ViewerBox) -> ViewerMove {
        if !x.is_finite() || !y.is_finite() {
            return ViewerMove::default();
        }
        if let Some(entry) = self.touches.iter_mut().find(|t| t.0 == pointer) {
            entry.1 = x;
            entry.2 = y;
        } else {
            return ViewerMove::default();
        }
        if self.safari_active {
            return ViewerMove::default();
        }
        if self.touches.len() == 2 {
            let Some((dist, mid_x, mid_y)) = self.current_pair() else {
                return ViewerMove::default();
            };
            if dist < MIN_PINCH_SPAN_PX {
                return ViewerMove::default();
            }
            let Some(anchor) = self.pinch_anchor else {
                self.pinch_anchor = Some(ViewerPinchAnchor {
                    start_dist: dist,
                    start_scale: self.scale,
                    start_pan_x: self.pan_x,
                    start_pan_y: self.pan_y,
                    start_mid_x: mid_x,
                    start_mid_y: mid_y,
                });
                return ViewerMove::default();
            };
            let ratio = dist / anchor.start_dist;
            let changed = self.apply_anchored_zoom(
                anchor.start_scale,
                anchor.start_pan_x,
                anchor.start_pan_y,
                anchor.start_mid_x,
                anchor.start_mid_y,
                ratio,
                mid_x,
                mid_y,
                box_rect,
            );
            return ViewerMove {
                changed,
                started_pan: false,
                started_swipe: false,
            };
        }
        if self.touches.len() == 1
            && !self.cooldown
            && let Some(mut pan) = self.pan_touch
            && pan.pointer == pointer
            && self.is_zoomed()
        {
            if !pan.panning {
                if (x - pan.start_x).hypot(y - pan.start_y) < MOVE_TOLERANCE_PX {
                    pan.last_x = x;
                    pan.last_y = y;
                    self.pan_touch = Some(pan);
                    return ViewerMove::default();
                }
                pan.panning = true;
                let dx = x - pan.start_x;
                let dy = y - pan.start_y;
                pan.last_x = x;
                pan.last_y = y;
                self.pan_touch = Some(pan);
                let changed = self.apply_pan_delta(dx, dy, box_rect);
                return ViewerMove {
                    changed,
                    started_pan: true,
                    started_swipe: false,
                };
            }
            let dx = x - pan.last_x;
            let dy = y - pan.last_y;
            pan.last_x = x;
            pan.last_y = y;
            self.pan_touch = Some(pan);
            let changed = self.apply_pan_delta(dx, dy, box_rect);
            return ViewerMove {
                changed,
                started_pan: false,
                started_swipe: false,
            };
        }
        if self.touches.len() == 1
            && !self.cooldown
            && let Some(mut swipe) = self.swipe_touch
            && swipe.pointer == pointer
            && !self.is_zoomed()
        {
            swipe.last_x = x;
            swipe.last_y = y;
            if !swipe.moved && (x - swipe.start_x).hypot(y - swipe.start_y) >= MOVE_TOLERANCE_PX {
                swipe.moved = true;
                self.swipe_touch = Some(swipe);
                return ViewerMove {
                    changed: false,
                    started_pan: false,
                    started_swipe: true,
                };
            }
            self.swipe_touch = Some(swipe);
            return ViewerMove::default();
        }
        ViewerMove::default()
    }

    /// Ends a touch pointer (`pointerup`). Suppresses tap when that pointer was panning
    /// or dragging past tap tolerance, and emits [`ViewerSwipe`] when a clear horizontal
    /// 1-finger swipe completed at `1.0x` zoom.
    pub fn up(&mut self, pointer: i32, x: f64, y: f64) -> ViewerUp {
        let was_panning = self
            .pan_touch
            .is_some_and(|p| p.pointer == pointer && p.panning);
        if self.pan_touch.is_some_and(|p| p.pointer == pointer) {
            self.pan_touch = None;
        }
        let finished_swipe = self
            .swipe_touch
            .filter(|s| s.pointer == pointer)
            .map(|mut s| {
                self.swipe_touch = None;
                if x.is_finite() && y.is_finite() {
                    s.last_x = x;
                    s.last_y = y;
                    if (x - s.start_x).hypot(y - s.start_y) >= MOVE_TOLERANCE_PX {
                        s.moved = true;
                    }
                }
                s
            });
        let was_swiping = finished_swipe.is_some_and(|s| s.moved);
        let swipe = finished_swipe.and_then(|s| {
            if self.is_zoomed() || self.cooldown || self.safari_active || self.touches.len() != 1 {
                return None;
            }
            classify_viewer_swipe(s.last_x - s.start_x, s.last_y - s.start_y)
        });
        self.touches.retain(|t| t.0 != pointer);
        if self.touches.len() < 2 {
            self.pinch_anchor = None;
        }
        if self.touches.is_empty() {
            self.cooldown = false;
        }
        ViewerUp {
            suppress_tap: was_panning || was_swiping,
            swipe,
        }
    }

    /// Cancels a touch pointer (`pointercancel`, `lostpointercapture`, or window fallback)
    /// without ever emitting a viewer swipe.
    pub fn cancel(&mut self, pointer: i32) {
        if self.pan_touch.is_some_and(|p| p.pointer == pointer) {
            self.pan_touch = None;
        }
        if self.swipe_touch.is_some_and(|s| s.pointer == pointer) {
            self.swipe_touch = None;
        }
        self.touches.retain(|t| t.0 != pointer);
        if self.touches.len() < 2 {
            self.pinch_anchor = None;
        }
        if self.touches.is_empty() {
            self.cooldown = false;
        }
    }

    /// Starts an iOS Safari `gesturestart` pinch inside the picture viewer.
    pub fn start_scale(&mut self) {
        self.pan_touch = None;
        self.swipe_touch = None;
        self.pinch_anchor = None;
        self.safari_anchor = None;
        self.safari_active = true;
        self.cooldown = true;
    }

    /// Feeds `event.scale` and gesture center `(client_x, client_y)` from iOS Safari
    /// `gesturechange` inside the viewer; returns `true` when zoom/pan changed.
    pub fn feed_scale(
        &mut self,
        scale: f64,
        client_x: f64,
        client_y: f64,
        box_rect: ViewerBox,
    ) -> bool {
        if !scale.is_finite() || scale <= 0.0 {
            return false;
        }
        let cx = if client_x.is_finite() {
            client_x
        } else {
            box_rect.left + box_rect.width * 0.5
        };
        let cy = if client_y.is_finite() {
            client_y
        } else {
            box_rect.top + box_rect.height * 0.5
        };
        let anchor = *self.safari_anchor.get_or_insert(ViewerSafariAnchor {
            start_scale: self.scale,
            start_pan_x: self.pan_x,
            start_pan_y: self.pan_y,
            start_x: cx,
            start_y: cy,
        });
        self.apply_anchored_zoom(
            anchor.start_scale,
            anchor.start_pan_x,
            anchor.start_pan_y,
            anchor.start_x,
            anchor.start_y,
            scale,
            cx,
            cy,
            box_rect,
        )
    }

    /// Ends an iOS Safari `gestureend` pinch inside the picture viewer.
    pub fn end_scale(&mut self) {
        self.clear_gesture();
    }

    fn current_pair(&self) -> Option<(f64, f64, f64)> {
        if self.touches.len() != 2 {
            return None;
        }
        let (x0, y0) = (self.touches[0].1, self.touches[0].2);
        let (x1, y1) = (self.touches[1].1, self.touches[1].2);
        let dist = (x1 - x0).hypot(y1 - y0);
        dist.is_finite()
            .then_some((dist, (x0 + x1) * 0.5, (y0 + y1) * 0.5))
    }

    #[expect(clippy::too_many_arguments)]
    fn apply_anchored_zoom(
        &mut self,
        start_scale: f64,
        start_pan_x: f64,
        start_pan_y: f64,
        start_mid_x: f64,
        start_mid_y: f64,
        ratio: f64,
        cur_mid_x: f64,
        cur_mid_y: f64,
        box_rect: ViewerBox,
    ) -> bool {
        if !ratio.is_finite() || ratio <= 0.0 {
            return false;
        }
        let raw_scale = (start_scale * ratio).clamp(VIEWER_ZOOM_MIN, VIEWER_ZOOM_MAX);
        if raw_scale <= VIEWER_ZOOM_SNAP {
            let changed = (self.scale - VIEWER_ZOOM_MIN).abs() > 1e-9
                || self.pan_x != 0.0
                || self.pan_y != 0.0;
            self.scale = VIEWER_ZOOM_MIN;
            self.pan_x = 0.0;
            self.pan_y = 0.0;
            return changed;
        }
        let box_cx = box_rect.left + box_rect.width.max(0.0) * 0.5;
        let box_cy = box_rect.top + box_rect.height.max(0.0) * 0.5;
        let zoom_factor = raw_scale / start_scale.max(VIEWER_ZOOM_MIN);
        let next_pan_x = cur_mid_x - box_cx - (start_mid_x - box_cx - start_pan_x) * zoom_factor;
        let next_pan_y = cur_mid_y - box_cy - (start_mid_y - box_cy - start_pan_y) * zoom_factor;
        let (clamped_x, clamped_y) = clamp_viewer_pan(next_pan_x, next_pan_y, raw_scale, box_rect);
        let changed = (self.scale - raw_scale).abs() > 1e-9
            || (self.pan_x - clamped_x).abs() > 1e-6
            || (self.pan_y - clamped_y).abs() > 1e-6;
        self.scale = raw_scale;
        self.pan_x = clamped_x;
        self.pan_y = clamped_y;
        changed
    }

    fn apply_pan_delta(&mut self, dx: f64, dy: f64, box_rect: ViewerBox) -> bool {
        let (nx, ny) = clamp_viewer_pan(self.pan_x + dx, self.pan_y + dy, self.scale, box_rect);
        let changed = (nx - self.pan_x).abs() > 1e-6 || (ny - self.pan_y).abs() > 1e-6;
        self.pan_x = nx;
        self.pan_y = ny;
        changed
    }
}

fn clamp_viewer_pan(pan_x: f64, pan_y: f64, scale: f64, box_rect: ViewerBox) -> (f64, f64) {
    let max_x = ((box_rect.fit_width.max(0.0) * scale - box_rect.width.max(0.0)) * 0.5).max(0.0);
    let max_y = ((box_rect.fit_height.max(0.0) * scale - box_rect.height.max(0.0)) * 0.5).max(0.0);
    (pan_x.clamp(-max_x, max_x), pan_y.clamp(-max_y, max_y))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 80 by 24 cells of 9 by 18 pixels, 22 pixels below the page's top (the top bar).
    const GRID: Grid = Grid {
        left: 0.0,
        top: 22.0,
        cell_width: 9.0,
        cell_height: 18.0,
        columns: 80,
        rows: 24,
    };

    /// Send and the keys of the bar are pressed by a finger that came down on them, and by no other:
    /// a room may have been there as it came down, or a message. Nor does one that came down on them
    /// do anything else.
    #[test]
    fn send_and_the_bars_keys_are_pressed_only_by_a_finger_that_came_down_on_them() {
        let enter = Some(BarKey::Enter);
        let room = Touched::Room("!room:example.org".into());
        let in_bar = Touched::BarRoom("!room:example.org".into());
        for touched in [room, in_bar, Touched::Else] {
            let ends = |key, send| TouchFor::new(Some(&touched), key, send);
            assert_eq!(ends(enter, false), TouchFor::Nothing, "{touched:?}");
            assert_eq!(ends(None, true), TouchFor::Nothing, "{touched:?}");
            assert_eq!(ends(None, false), TouchFor::App, "{touched:?}");
        }
        let on_key = |key, send| TouchFor::new(Some(&Touched::Key), key, send);
        assert_eq!(on_key(enter, false), TouchFor::Key(BarKey::Enter));
        assert_eq!(on_key(None, true), TouchFor::Nothing);
        assert_eq!(on_key(None, false), TouchFor::Nothing);
        let on_send = |key, send| TouchFor::new(Some(&Touched::Send), key, send);
        assert_eq!(on_send(None, true), TouchFor::Send);
        assert_eq!(on_send(enter, false), TouchFor::Nothing);
        assert_eq!(on_send(None, false), TouchFor::Nothing);
    }

    /// Where the app could not say what the finger came down on, what is there as it leaves counts.
    #[test]
    fn a_finger_of_which_nothing_is_known_presses_what_is_there() {
        let enter = Some(BarKey::Enter);
        let unknown = |key, send| TouchFor::new(None, key, send);
        assert_eq!(unknown(enter, false), TouchFor::Key(BarKey::Enter));
        assert_eq!(unknown(None, true), TouchFor::Send);
        assert_eq!(unknown(None, false), TouchFor::App);
    }

    /// What a finger holds ends with its touch, whichever way that ends.
    #[test]
    fn a_long_press_is_known_until_its_touch_ends() {
        type Ends = fn(&mut TouchGesture);
        let ends: [Ends; 5] = [
            |touch| {
                touch.up(7, 900.0);
            },
            |touch| {
                touch.cancel(7);
            },
            TouchGesture::clear,
            |touch| touch.reset_for_primary(8),
            |touch| {
                // The next finger, on the same spot.
                touch.up(7, 900.0);
                touch.down(8, 100.0, 100.0, 1000.0, &GRID);
            },
        ];
        for (case, end) in ends.into_iter().enumerate() {
            let mut touch = TouchGesture::default();
            let generation = touch.down(7, 100.0, 100.0, 0.0, &GRID).unwrap();
            assert_eq!(touch.long_pressed(), None, "{case}");
            touch.long_press(7, generation).unwrap();
            let held = Some((generation, (100.0, 100.0)));
            assert_eq!(touch.long_pressed(), held, "{case}");
            // Another finger ends it only by one of these, and moving does not.
            touch.cancel(8);
            touch.move_to(7, 100.0, 300.0, 600.0, &GRID);
            assert_eq!(touch.long_pressed(), held, "{case}");
            end(&mut touch);
            assert_eq!(touch.long_pressed(), None, "{case}");
        }
    }

    #[test]
    fn a_point_is_in_the_cell_it_falls_in() {
        assert_eq!(GRID.cell_at(0.0, 22.0), Some((0, 0)));
        assert_eq!(GRID.cell_at(8.9, 39.9), Some((0, 0)));
        assert_eq!(GRID.cell_at(9.0, 40.0), Some((1, 1)));
        assert_eq!(GRID.cell_at(719.9, 22.0 + 431.9), Some((79, 23)));
        // Above the grid (the top bar), left of it, and the strip beyond the last cell.
        assert_eq!(GRID.cell_at(10.0, 21.0), None);
        assert_eq!(GRID.cell_at(-0.5, 30.0), None);
        assert_eq!(GRID.cell_at(720.0, 30.0), None);
        assert_eq!(GRID.cell_at(10.0, 22.0 + 432.0), None);
        assert_eq!(GRID.cell_at(f64::NAN, 30.0), None);
    }

    /// On a phone the cells are a whole number of the screen's pixels high, which is a fraction of
    /// the page's, and a finger is on such a pixel: on the first one of a row as often as on any.
    #[test]
    fn a_point_on_a_border_at_a_fraction_of_a_pixel_is_in_the_cell_that_begins_there() {
        for (finer, high, wide) in [(2.8125, 49.0, 24.0), (2.625, 46.0, 25.0), (3.5, 61.0, 31.0)] {
            // (The size comes through an `f32`, as the page is told it.)
            let size = |pixels: f64| f64::from((pixels / finer) as f32);
            let grid = Grid {
                left: 4.0 / finer,
                top: 11.0 / finer,
                cell_width: size(wide),
                cell_height: size(high),
                columns: 41,
                rows: 47,
            };
            for row in 0..grid.rows {
                let border = 11.0 + high * f64::from(row);
                for (pixel, there) in [
                    (border, row),
                    (border + 1.0, row),
                    (border + high - 1.0, row),
                ] {
                    let y = pixel / finer;
                    assert_eq!(grid.cell_at(10.0, y).map(|cell| cell.1), Some(there), "{y}");
                    assert_eq!(
                        grid.cell_near(10.0, y).map(|cell| cell.1),
                        Some(there),
                        "{y}"
                    );
                }
            }
            for column in 0..grid.columns {
                let x = (4.0 + wide * f64::from(column)) / finer;
                assert_eq!(
                    grid.cell_at(x, 30.0).map(|cell| cell.0),
                    Some(column),
                    "{x}"
                );
                assert_eq!(
                    grid.cell_near(x, 30.0).map(|cell| cell.0),
                    Some(column),
                    "{x}"
                );
            }
        }
    }

    #[test]
    fn a_drag_beyond_the_grid_stays_on_its_edge() {
        assert_eq!(GRID.cell_near(-50.0, 0.0), Some((0, 0)));
        assert_eq!(GRID.cell_near(5000.0, 5000.0), Some((79, 23)));
        assert_eq!(GRID.cell_near(100.0, 5000.0), Some((11, 23)));
        assert_eq!(GRID.cell_near(100.0, 40.0), GRID.cell_at(100.0, 40.0));
    }

    #[test]
    fn a_grid_without_a_size_has_no_cells() {
        for grid in [
            Grid {
                cell_width: 0.0,
                ..GRID
            },
            Grid {
                cell_height: -1.0,
                ..GRID
            },
            Grid { columns: 0, ..GRID },
            Grid { rows: 0, ..GRID },
        ] {
            assert_eq!(grid.cell_at(10.0, 30.0), None);
            assert_eq!(grid.cell_near(10.0, 30.0), None);
        }
    }

    #[test]
    fn buttons_and_modifiers() {
        assert_eq!(button(0), Some(MouseButton::Left));
        assert_eq!(button(1), Some(MouseButton::Middle));
        assert_eq!(button(2), Some(MouseButton::Right));
        assert_eq!(button(3), None);
        assert_eq!(button(-1), None);
        assert_eq!(modifiers(false, false, false), KeyModifiers::NONE);
        assert_eq!(
            modifiers(true, false, true),
            KeyModifiers::SHIFT | KeyModifiers::ALT
        );
        assert_eq!(modifiers(false, true, false), KeyModifiers::CONTROL);
    }

    #[test]
    fn wheel_converts_pixel_line_and_page_modes_to_lines() {
        // Pixel mode: 18 px cell height -> 54 px is 3 lines.
        assert_eq!(wheel_lines(54.0, DELTA_PIXEL, &GRID), 3.0);
        assert_eq!(wheel_lines(-36.0, DELTA_PIXEL, &GRID), -2.0);
        // Line mode: passed straight through.
        assert_eq!(wheel_lines(3.0, DELTA_LINE, &GRID), 3.0);
        assert_eq!(wheel_lines(-1.0, DELTA_LINE, &GRID), -1.0);
        // Page mode: 24 rows -> 1 page is 24 lines.
        assert_eq!(wheel_lines(1.0, DELTA_PAGE, &GRID), 24.0);
        assert_eq!(wheel_lines(-0.5, DELTA_PAGE, &GRID), -12.0);
        // Zero, non-finite and unmeasured grids produce 0.
        assert_eq!(wheel_lines(0.0, DELTA_PIXEL, &GRID), 0.0);
        assert_eq!(wheel_lines(f64::NAN, DELTA_PIXEL, &GRID), 0.0);
        assert_eq!(wheel_lines(f64::INFINITY, DELTA_LINE, &GRID), 0.0);
        assert_eq!(
            wheel_lines(
                54.0,
                DELTA_PIXEL,
                &Grid {
                    cell_height: 0.0,
                    ..GRID
                }
            ),
            0.0
        );
        assert_eq!(wheel_lines(1.0, DELTA_PAGE, &Grid { rows: 0, ..GRID }), 0.0);
    }

    #[test]
    fn wheel_scroll_accumulates_trackpad_pixels_and_resets_on_reversal_pause_or_pane_switch() {
        let mut wheel = WheelScroll::default();
        // Three 6 px ticks on an 18 px cell add up to one line down (+1).
        assert_eq!(wheel.feed(6.0, DELTA_PIXEL, 100.0, 2, &GRID), None);
        assert_eq!(wheel.feed(6.0, DELTA_PIXEL, 120.0, 2, &GRID), None);
        assert_eq!(wheel.feed(6.0, DELTA_PIXEL, 140.0, 2, &GRID), Some(1));
        // A 100 px desktop notch emits 5 lines (-5) and keeps the 10 px remainder.
        assert_eq!(wheel.feed(-100.0, DELTA_PIXEL, 160.0, 2, &GRID), Some(-5));
        // Another -8 px finishes the 6th line (-1).
        assert_eq!(wheel.feed(-8.0, DELTA_PIXEL, 180.0, 2, &GRID), Some(-1));
        // Reversing direction discards any leftover fractional remainder.
        assert_eq!(wheel.feed(-12.0, DELTA_PIXEL, 200.0, 2, &GRID), None);
        assert_eq!(wheel.feed(12.0, DELTA_PIXEL, 220.0, 2, &GRID), None);
        assert_eq!(wheel.feed(6.0, DELTA_PIXEL, 240.0, 2, &GRID), Some(1));
        // Idle pause > WHEEL_PAUSE_MS (250 ms) resets fractional remainder.
        assert_eq!(wheel.feed(12.0, DELTA_PIXEL, 300.0, 2, &GRID), None);
        assert_eq!(wheel.feed(8.0, DELTA_PIXEL, 700.0, 2, &GRID), None);
        // Switching panes resets fractional remainder even without pausing:
        // start fresh after a pause on pane 2 (12 px remainder), then 8 px on pane 1
        // 20 ms later must not combine with pane 2's remainder.
        assert_eq!(wheel.feed(12.0, DELTA_PIXEL, 1000.0, 2, &GRID), None);
        assert_eq!(wheel.feed(8.0, DELTA_PIXEL, 1020.0, 1, &GRID), None);
        assert_eq!(wheel.feed(10.0, DELTA_PIXEL, 1040.0, 1, &GRID), Some(1));
        // Line and page modes emit whole signed lines, capped at MAX_SCROLL_STEPS.
        assert_eq!(wheel.feed(3.0, DELTA_LINE, 1060.0, 1, &GRID), Some(3));
        assert_eq!(
            wheel.feed(-2.0, DELTA_PAGE, 1080.0, 1, &GRID),
            Some(-MAX_SCROLL_STEPS)
        );
    }

    #[test]
    fn touch_tap_and_small_jitter() {
        let mut touch = TouchGesture::default();
        assert!(!touch.is_active());
        // Outside the grid is ignored.
        assert_eq!(touch.down(1, 10.0, 5.0, 0.0, &GRID), None);
        assert!(!touch.is_active());

        let token = touch.down(1, 45.0, 76.0, 10.0, &GRID).unwrap();
        assert!(touch.is_active());
        assert!(touch.tracks(1));
        // Small movement (< 10 px) keeps the tap alive.
        assert_eq!(touch.move_to(1, 50.0, 81.0, 20.0, &GRID), None);
        assert_eq!(touch.up(1, 30.0), Some(TouchEffect::Tap { cell: (5, 3) }));
        assert!(!touch.is_active());
        // A stale timer firing after lift does nothing.
        assert_eq!(touch.long_press(1, token), None);
    }

    #[test]
    fn touch_long_press_fires_once_and_suppresses_tap_and_swipe() {
        let mut touch = TouchGesture::default();
        let token = touch.down(7, 90.0, 112.0, 0.0, &GRID).unwrap();
        // Slight jitter (< 10 px) still allows long press.
        assert_eq!(touch.move_to(7, 93.0, 115.0, 50.0, &GRID), None);
        // Wrong pointer or wrong generation is ignored.
        assert_eq!(touch.long_press(8, token), None);
        assert_eq!(touch.long_press(7, token + 1), None);
        assert_eq!(
            touch.long_press(7, token),
            Some(TouchEffect::LongPress { cell: (10, 5) })
        );
        // Moving or lifting after long press does not swipe or tap.
        assert_eq!(touch.move_to(7, 90.0, 200.0, 520.0, &GRID), None);
        assert_eq!(touch.up(7, 540.0), None);
        assert!(!touch.is_active());
    }

    #[test]
    fn touch_move_cancels_long_press_and_swipes_by_cell_heights() {
        let mut touch = TouchGesture::default();
        let token = touch.down(2, 100.0, 200.0, 0.0, &GRID).unwrap();
        // Moving >= 10 px enters swipe mode; 12 px < 18 px cell height so no scroll yet.
        assert_eq!(touch.move_to(2, 100.0, 212.0, 100.0, &GRID), None);
        // Long press is now cancelled.
        assert_eq!(touch.long_press(2, token), None);
        // 6 px more down = 18 px total -> -1 line (natural scrolling up) at start_cell.
        assert_eq!(
            touch.move_to(2, 100.0, 218.0, 200.0, &GRID),
            Some(TouchEffect::Swipe {
                lines: -1,
                cell: (11, 9),
            })
        );
        // 36 px more down (drifting horizontally too) -> -2 lines still at start_cell.
        assert_eq!(
            touch.move_to(2, 10.0, 254.0, 300.0, &GRID),
            Some(TouchEffect::Swipe {
                lines: -2,
                cell: (11, 9),
            })
        );
        // Dragging up 54 px -> +3 lines still at start_cell.
        assert_eq!(
            touch.move_to(2, 10.0, 200.0, 400.0, &GRID),
            Some(TouchEffect::Swipe {
                lines: 3,
                cell: (11, 9),
            })
        );
        // Lifting after pausing (> 80 ms) does not tap or glide.
        assert_eq!(touch.up(2, 500.0), None);
        assert!(!touch.is_active());
    }

    #[test]
    fn second_finger_is_ignored_and_cancel_clears() {
        let mut touch = TouchGesture::default();
        let token = touch.down(1, 50.0, 60.0, 0.0, &GRID).unwrap();
        // A second finger is ignored completely.
        assert_eq!(touch.down(2, 150.0, 160.0, 10.0, &GRID), None);
        assert_eq!(touch.move_to(2, 150.0, 260.0, 20.0, &GRID), None);
        assert_eq!(touch.up(2, 30.0), None);
        assert!(!touch.cancel(2));
        assert!(touch.tracks(1));

        // Cancelling the tracked finger clears state and invalidates its timer.
        assert!(touch.cancel(1));
        assert!(!touch.is_active());
        assert_eq!(touch.long_press(1, token), None);
        assert_eq!(touch.up(1, 40.0), None);

        // A new touch gets a fresh token; the old token cannot fire it.
        let token2 = touch.down(1, 50.0, 60.0, 50.0, &GRID).unwrap();
        assert_ne!(token, token2);
        assert_eq!(touch.long_press(1, token), None);
        // Clearing (e.g. window blur / hidden tab) drops the touch and invalidates its timer.
        touch.clear();
        assert!(!touch.is_active());
        assert_eq!(touch.long_press(1, token2), None);

        let token3 = touch.down(1, 50.0, 60.0, 60.0, &GRID).unwrap();
        assert_eq!(
            touch.long_press(1, token3),
            Some(TouchEffect::LongPress { cell: (5, 2) })
        );
    }

    #[test]
    fn touch_swipe_fling_launches_glide_and_pause_or_slow_suppresses() {
        let mut touch = TouchGesture::default();
        // Fast downward fling (~1.5 px/ms finger -> 1.5 * GLIDE_VELOCITY_GAIN launch):
        // emits GlideStart with positive boosted velocity.
        touch.down(1, 100.0, 100.0, 1000.0, &GRID).unwrap();
        touch.move_to(1, 100.0, 130.0, 1020.0, &GRID);
        touch.move_to(1, 100.0, 160.0, 1040.0, &GRID);
        touch.move_to(1, 100.0, 190.0, 1060.0, &GRID);
        let effect = touch.up(1, 1065.0);
        match effect {
            Some(TouchEffect::GlideStart {
                velocity_px_per_ms,
                cell,
            }) => {
                let expected = 1.5 * GLIDE_VELOCITY_GAIN;
                assert!(
                    (velocity_px_per_ms - expected).abs() < 1e-6,
                    "{velocity_px_per_ms} != {expected}"
                );
                assert_eq!(cell, (11, 4));
            }
            other => panic!("expected GlideStart, got {other:?}"),
        }

        // Fast fling capped at MAX_GLIDE_VELOCITY.
        touch.down(1, 100.0, 300.0, 2000.0, &GRID).unwrap();
        touch.move_to(1, 100.0, 200.0, 2010.0, &GRID); // -10 px/ms -> capped -MAX_GLIDE_VELOCITY
        match touch.up(1, 2012.0) {
            Some(TouchEffect::GlideStart {
                velocity_px_per_ms, ..
            }) => {
                assert_eq!(velocity_px_per_ms, -MAX_GLIDE_VELOCITY);
            }
            other => panic!("expected capped GlideStart, got {other:?}"),
        }

        // Pausing >= 80 ms before lifting suppresses glide.
        touch.down(1, 100.0, 100.0, 3000.0, &GRID).unwrap();
        touch.move_to(1, 100.0, 160.0, 3020.0, &GRID);
        assert_eq!(touch.up(1, 3110.0), None);

        // Slow drag (< MIN_GLIDE_VELOCITY 0.25 px/ms) suppresses glide even with gain.
        touch.down(1, 100.0, 100.0, 4000.0, &GRID).unwrap();
        touch.move_to(1, 100.0, 110.5, 4070.0, &GRID); // 0.15 px/ms inside 80 ms window
        assert_eq!(touch.up(1, 4075.0), None);
    }

    #[test]
    fn scroll_glide_integrates_decays_stops_and_cancels() {
        let mut glide = ScrollGlide::default();
        assert!(!glide.is_active());
        assert_eq!(glide.step(100.0, 18.0), None);

        // Downward flick (+1.5 px/ms) -> negative lines (natural scrolling up).
        glide.start(1.5, (12, 8), 1000.0);
        assert!(glide.is_active());
        let mut total_up = 0usize;
        let mut t = 1000.0;
        for _ in 0..150 {
            t += 16.0;
            if let Some((lines, cell)) = glide.step(t, 18.0) {
                assert!(lines < 0, "expected negative (up) lines, got {lines}");
                assert_eq!(cell, (12, 8));
                total_up += usize::from(lines.unsigned_abs());
            }
            if !glide.is_active() {
                break;
            }
        }
        assert!(!glide.is_active(), "glide must stop after decaying");
        assert!(
            total_up >= 25,
            "expected substantial inertia steps, got {total_up}"
        );

        // Upward flick (-1.5 px/ms) -> positive lines (down).
        glide.start(-1.5, (5, 4), 2000.0);
        let first = glide.step(2016.0, 18.0);
        assert_eq!(first, Some((1, (5, 4))));

        // Cancel stops immediately and clears remainder.
        glide.cancel();
        assert!(!glide.is_active());
        assert_eq!(glide.step(2032.0, 18.0), None);
    }

    #[test]
    fn pinch_zoom_hysteresis_reanchor_cooldown_and_safari_scale() {
        let mut pinch = PinchZoom::default();
        assert!(!pinch.blocks_single_touch());

        // Single finger does not start pinch.
        assert_eq!(pinch.down(1, 100.0, 100.0, false), PinchStart::None);
        assert!(!pinch.blocks_single_touch());

        // Second finger (< 20 px span) still cancels single-touch gesture/glide and enters cooldown.
        assert_eq!(pinch.down(2, 110.0, 100.0, false), PinchStart::Started);
        assert!(pinch.blocks_single_touch());
        // Moving within < 20 px does not step, once >= 20 px it anchors without stepping.
        assert_eq!(pinch.move_to(2, 115.0, 100.0, false), 0);
        assert_eq!(pinch.move_to(2, 200.0, 100.0, false), 0); // anchored at 100 px

        // Jitter below 1.12 / above 1/1.12 produces 0 steps.
        assert_eq!(pinch.move_to(2, 211.0, 100.0, false), 0); // 111 / 100 = 1.11
        assert_eq!(pinch.move_to(2, 190.0, 100.0, false), 0); // 90 / 100 = 0.90 > 0.8928

        // Crossing 1.12 steps +1 and re-anchors to current distance (112 px).
        assert_eq!(pinch.move_to(2, 212.0, 100.0, false), 1);
        // Hysteresis prevents immediate flip back on small inward jitter (112 -> 104, ratio 0.928).
        assert_eq!(pinch.move_to(2, 204.0, 100.0, false), 0);
        // Continuing outward past 112 * 1.12 = 125.44 steps +1 again and re-anchors.
        assert_eq!(pinch.move_to(2, 226.0, 100.0, false), 1); // span 126
        // Pinching inward past 126 / 1.12 = 112.5 steps -1.
        assert_eq!(pinch.move_to(2, 212.0, 100.0, false), -1); // span 112

        // Lifting ONE finger clears active pinch, but keeps single-touch blocked until ALL lift!
        pinch.up(2);
        assert!(!pinch.is_pinching());
        assert!(pinch.blocks_single_touch());
        assert_eq!(pinch.move_to(1, 100.0, 200.0, false), 0);
        // Lifting the last finger clears cooldown.
        pinch.up(1);
        assert!(!pinch.blocks_single_touch());

        // When viewer_open == true, two fingers do NOT start pinch or step text size.
        assert_eq!(pinch.down(1, 100.0, 100.0, true), PinchStart::None);
        assert_eq!(pinch.down(2, 200.0, 100.0, true), PinchStart::None);
        assert!(!pinch.blocks_single_touch());
        assert_eq!(pinch.move_to(2, 300.0, 100.0, true), 0);
        pinch.up(1);
        pinch.up(2);

        // iOS Safari gesture* scale feed shares the same hysteresis and suppresses
        // concurrent two-pointer move_to steps so Safari never double-steps.
        assert_eq!(pinch.down(1, 100.0, 100.0, false), PinchStart::None);
        assert_eq!(pinch.down(2, 200.0, 100.0, false), PinchStart::Started);
        pinch.start_scale(false);
        assert!(pinch.blocks_single_touch());
        assert_eq!(pinch.move_to(2, 350.0, 100.0, false), 0); // suppressed while safari_active
        assert_eq!(pinch.feed_scale(1.10, false), 0);
        assert_eq!(pinch.feed_scale(1.13, false), 1);
        assert_eq!(pinch.feed_scale(1.08, false), 0); // hysteresis
        assert_eq!(pinch.feed_scale(1.27, false), 1); // 1.27 / 1.13 = 1.1239
        assert_eq!(pinch.feed_scale(1.13, false), -1); // 1.13 / 1.27 = 0.8898
        assert_eq!(pinch.feed_scale(2.0, true), 0); // ignored when viewer_open
        pinch.end_scale();
        assert!(!pinch.blocks_single_touch());
        pinch.up(2);
        pinch.up(1);
        assert!(!pinch.blocks_single_touch());
    }

    #[test]
    fn safari_gesture_with_dropped_pointerup_unblocks_next_tap() {
        let mut pinch = PinchZoom::default();
        let mut touch = TouchGesture::default();

        // First finger starts, second finger joins, Safari gesturestart clears touch.
        assert!(touch.down(1, 50.0, 50.0, 0.0, &GRID).is_some());
        assert_eq!(pinch.down(1, 50.0, 50.0, false), PinchStart::None);
        assert_eq!(pinch.down(2, 150.0, 50.0, false), PinchStart::Started);
        touch.clear();
        pinch.start_scale(false);
        assert_eq!(pinch.feed_scale(1.20, false), 1);
        assert!(pinch.blocks_single_touch());

        // Grid rebuild drops pointerup for both pointers; only gestureend arrives.
        pinch.end_scale();
        assert!(!pinch.blocks_single_touch());
        assert_eq!(pinch.touch_count(), 0);

        // Next tap works immediately.
        assert!(touch.down(3, 60.0, 60.0, 100.0, &GRID).is_some());
        assert_eq!(touch.up(3, 120.0), Some(TouchEffect::Tap { cell: (6, 2) }));
    }

    #[test]
    fn two_pointer_pinch_with_dropped_pointerup_recovers_on_primary_and_no_active_touches() {
        let mut pinch = PinchZoom::default();
        assert_eq!(pinch.down(1, 100.0, 100.0, false), PinchStart::None);
        assert_eq!(pinch.down(2, 200.0, 100.0, false), PinchStart::Started);
        assert_eq!(pinch.move_to(2, 240.0, 100.0, false), 1);
        assert!(pinch.blocks_single_touch());

        // Dropped pointerup: reset_for_primary clears orphaned pointers and cooldown.
        pinch.reset_for_primary(3);
        assert!(!pinch.blocks_single_touch());
        assert_eq!(pinch.touch_count(), 0);

        // Re-pinch, drop pointerup again, and recover via sync_no_active_touches.
        assert_eq!(pinch.down(3, 100.0, 100.0, false), PinchStart::None);
        assert_eq!(pinch.down(4, 200.0, 100.0, false), PinchStart::Started);
        assert!(pinch.blocks_single_touch());
        pinch.sync_no_active_touches();
        assert!(!pinch.blocks_single_touch());
        assert_eq!(pinch.touch_count(), 0);
    }

    #[test]
    fn touch_gesture_with_dropped_pointerup_recovers_on_primary() {
        let mut touch = TouchGesture::default();
        let token1 = touch.down(1, 45.0, 76.0, 10.0, &GRID).unwrap();
        assert_eq!(touch.active_pointer(), Some(1));

        // Pointer 1's pointerup was dropped; pointer 2 arrives as primary.
        touch.reset_for_primary(2);
        assert!(!touch.is_active());
        assert_eq!(touch.active_pointer(), None);
        // Old long-press timer for pointer 1 no longer fires.
        assert_eq!(touch.long_press(1, token1), None);

        assert!(touch.down(2, 90.0, 112.0, 50.0, &GRID).is_some());
        assert_eq!(touch.up(2, 80.0), Some(TouchEffect::Tap { cell: (10, 5) }));
    }

    #[test]
    fn normal_two_finger_pinch_still_steps_and_blocks_until_lift() {
        let mut pinch = PinchZoom::default();
        assert_eq!(pinch.down(10, 100.0, 100.0, false), PinchStart::None);
        pinch.reset_for_primary(10); // primary pointer down keeps itself if already present
        assert_eq!(pinch.down(11, 200.0, 100.0, false), PinchStart::Started);
        assert!(pinch.blocks_single_touch());
        assert_eq!(pinch.move_to(11, 230.0, 100.0, false), 1);
        assert!(pinch.blocks_single_touch());
        pinch.up(11);
        // One finger still down -> still blocks single touch until it lifts.
        assert!(pinch.blocks_single_touch());
        pinch.up(10);
        assert!(!pinch.blocks_single_touch());
    }

    #[test]
    fn touch_tap_locks_cell_at_pointerdown_even_if_grid_shrinks() {
        let mut grid = Grid {
            left: 0.0,
            top: 0.0,
            cell_width: 10.0,
            cell_height: 20.0,
            columns: 40,
            rows: 30,
        };
        let mut touch = TouchGesture::default();
        // Tap starts on row 25 (e.g. composer before soft keyboard rises).
        let x = 155.0; // col 15
        let y = 510.0; // row 25
        let expected_cell = grid.cell_at(x, y).unwrap();
        assert_eq!(expected_cell, (15, 25));

        assert!(touch.down(1, x, y, 100.0, &grid).is_some());

        // Soft keyboard rises before pointerup, shrinking the grid so row 25 is no longer
        // inside it and (x, y) would map outside or to a different cell.
        grid.rows = 15;
        assert_eq!(grid.cell_at(x, y), None);

        // Micro-jitter (< MOVE_TOLERANCE_PX) keeps tap pending and still emits the
        // pointerdown cell on pointerup.
        assert_eq!(touch.move_to(1, x + 2.0, y - 3.0, 115.0, &grid), None);
        assert_eq!(
            touch.up(1, 130.0),
            Some(TouchEffect::Tap {
                cell: expected_cell
            })
        );
    }

    #[test]
    fn viewer_zoom_pinch_pan_bounds_snap_and_safari_gestures() {
        let mut vz = ViewerZoom::default();
        let rect = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0); // center (200, 320)
        assert!(!vz.is_zoomed());
        assert_eq!(vz.scale(), 1.0);
        assert_eq!(vz.pan_css(), (0.0, 0.0));

        // Single touch at 1x does not start pinch or pan; a short drag (< VIEWER_SWIPE_MIN_PX)
        // suppresses tap without stepping.
        assert_eq!(vz.down(0, 150.0, 320.0, rect), PinchStart::None);
        assert!(!vz.blocks_single_touch());
        assert_eq!(
            vz.move_to(0, 180.0, 320.0, rect),
            ViewerMove {
                changed: false,
                started_pan: false,
                started_swipe: true,
            }
        );
        assert_eq!(
            vz.up(0, 180.0, 320.0),
            ViewerUp {
                suppress_tap: true,
                swipe: None,
            }
        );

        // Second finger starts pinch and blocks single touch.
        assert_eq!(vz.down(1, 150.0, 320.0, rect), PinchStart::None);
        assert_eq!(vz.down(2, 250.0, 320.0, rect), PinchStart::Started);
        assert!(vz.blocks_single_touch());
        assert!(vz.is_pinching());

        // Pinch out from span 100 to span 250 around center -> scale 2.5, centered pan (0, 0).
        let mv = vz.move_to(2, 325.0, 320.0, rect);
        let mv2 = vz.move_to(1, 75.0, 320.0, rect);
        assert!(mv.changed || mv2.changed);
        assert!((vz.scale() - 2.5).abs() < 1e-6, "scale={}", vz.scale());
        assert!(vz.is_zoomed());
        assert!((vz.pan_css().0).abs() < 1e-6);
        assert!((vz.pan_css().1).abs() < 1e-6);

        // Lifting 1 finger keeps cooldown active until the 2nd finger lifts (no stray tap).
        assert_eq!(vz.up(2, 325.0, 320.0), ViewerUp::default());
        assert!(vz.blocks_single_touch());
        assert_eq!(vz.up(1, 75.0, 320.0), ViewerUp::default());
        assert!(!vz.blocks_single_touch());

        // Zoomed 1-finger small jitter (< MOVE_TOLERANCE_PX) keeps tap alive!
        assert_eq!(vz.down(3, 200.0, 320.0, rect), PinchStart::None);
        assert_eq!(
            vz.move_to(3, 204.0, 323.0, rect),
            ViewerMove {
                changed: false,
                started_pan: false,
                started_swipe: false,
            }
        );
        assert!(!vz.blocks_single_touch());
        assert_eq!(vz.up(3, 204.0, 323.0), ViewerUp::default()); // not panning -> caller emits Tap normally

        // Zoomed 1-finger drag (>= MOVE_TOLERANCE_PX) enters pan mode, clamps to bounds, and
        // reports suppress_tap=true with swipe=None on lift (NEVER steps while zoomed!).
        assert_eq!(vz.down(4, 200.0, 320.0, rect), PinchStart::None);
        let pan1 = vz.move_to(4, 250.0, 360.0, rect);
        assert_eq!(
            pan1,
            ViewerMove {
                changed: true,
                started_pan: true,
                started_swipe: false,
            }
        );
        assert!(vz.blocks_single_touch());
        assert!((vz.pan_css().0 - 50.0).abs() < 1e-6);
        assert!((vz.pan_css().1 - 40.0).abs() < 1e-6);
        // Drag past max pan -> clamped to box_w*(scale-1)/2 = 300, box_h*(scale-1)/2 = 450.
        let pan2 = vz.move_to(4, 1200.0, 1200.0, rect);
        assert!(pan2.changed);
        assert!((vz.pan_css().0 - 300.0).abs() < 1e-6);
        assert!((vz.pan_css().1 - 450.0).abs() < 1e-6);
        assert_eq!(
            vz.up(4, 1200.0, 1200.0),
            ViewerUp {
                suppress_tap: true,
                swipe: None,
            }
        );
        assert!(!vz.blocks_single_touch());

        // Pinching beyond 5.0 clamps to VIEWER_ZOOM_MAX; pinching back to <= 1.01 snaps to 1.0.
        vz.down(5, 100.0, 320.0, rect);
        vz.down(6, 200.0, 320.0, rect);
        vz.move_to(6, 500.0, 320.0, rect); // ratio 4.0 * 2.5 = 10 -> clamped 5.0
        assert_eq!(vz.scale(), VIEWER_ZOOM_MAX);
        vz.move_to(6, 130.0, 320.0, rect); // ratio 0.3 * 2.5 = 0.75 -> snapped 1.0, pan (0,0)
        assert_eq!(vz.scale(), 1.0);
        assert_eq!(vz.pan_css(), (0.0, 0.0));
        assert!(!vz.is_zoomed());
        assert_eq!(vz.up(5, 100.0, 320.0), ViewerUp::default());
        assert_eq!(vz.up(6, 130.0, 320.0), ViewerUp::default());

        // Safari gesture* suppresses concurrent pointermove double-stepping and clears cleanly.
        vz.down(7, 150.0, 320.0, rect);
        vz.down(8, 250.0, 320.0, rect);
        vz.start_scale();
        assert!(vz.blocks_single_touch());
        assert_eq!(
            vz.move_to(8, 350.0, 320.0, rect),
            ViewerMove {
                changed: false,
                started_pan: false,
                started_swipe: false,
            }
        );
        assert!(vz.feed_scale(2.0, 200.0, 320.0, rect));
        assert!((vz.scale() - 2.0).abs() < 1e-6);
        vz.end_scale();
        assert!(!vz.blocks_single_touch());
        assert_eq!(vz.touch_count(), 0);

        // Dropped pointerup recovery via reset_for_primary and sync_no_active_touches.
        vz.down(9, 150.0, 320.0, rect);
        vz.down(10, 250.0, 320.0, rect);
        assert!(vz.blocks_single_touch());
        vz.reset_for_primary(11);
        assert!(!vz.blocks_single_touch());
        assert_eq!(vz.touch_count(), 0);

        vz.down(11, 150.0, 320.0, rect);
        vz.down(12, 250.0, 320.0, rect);
        assert!(vz.blocks_single_touch());
        vz.sync_no_active_touches();
        assert!(!vz.blocks_single_touch());
        vz.reset();
        assert_eq!(vz.scale(), 1.0);

        // Aspect-aware pan clamping: a wide 3:1 image (1200x400) inside a 400x600 portrait box
        // fits at 400x(400/3). At 2.0x (zoom_h=266.67 < 600) vertical pan stays 0; at 5.0x
        // (zoom_h=666.67) vertical pan clamps to (666.67 - 600) / 2 = 33.33, never off-screen.
        let wide_box = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0).with_image_size(1200, 400);
        vz.down(20, 150.0, 320.0, wide_box);
        vz.down(21, 250.0, 320.0, wide_box);
        vz.move_to(21, 350.0, 320.0, wide_box); // 2.0x
        vz.up(20, 150.0, 320.0);
        vz.up(21, 350.0, 320.0);
        vz.down(22, 200.0, 320.0, wide_box);
        vz.move_to(22, 900.0, 900.0, wide_box);
        assert!((vz.pan_css().0 - 200.0).abs() < 1e-6);
        assert!((vz.pan_css().1).abs() < 1e-6, "pan_y={}", vz.pan_css().1);
        vz.up(22, 900.0, 900.0);

        vz.down(23, 150.0, 320.0, wide_box);
        vz.down(24, 250.0, 320.0, wide_box);
        vz.move_to(24, 550.0, 320.0, wide_box); // >= 5.0x -> clamped 5.0x
        vz.up(23, 150.0, 320.0);
        vz.up(24, 550.0, 320.0);
        vz.down(25, 200.0, 320.0, wide_box);
        vz.move_to(25, 200.0, 900.0, wide_box);
        let expected_max_y = (400.0 / 3.0 * 5.0 - 600.0) * 0.5;
        assert!(
            (vz.pan_css().1 - expected_max_y).abs() < 1e-6,
            "pan_y={} expected={expected_max_y}",
            vz.pan_css().1
        );
        vz.up(25, 200.0, 900.0);
    }

    #[test]
    fn sync_viewer_zoom_id_preserves_zoom_across_popups_and_resets_on_switch_or_close() {
        let mut last_id = None;

        // Opening picture 10 does not reset and records ID 10.
        assert!(!sync_viewer_zoom_id(&mut last_id, true, Some(10)));
        assert_eq!(last_id, Some(10));

        // Opening Command Palette or Help over the viewer hides its placement (None)
        // while viewer_open stays true: last_id is preserved and zoom does NOT reset.
        assert!(!sync_viewer_zoom_id(&mut last_id, true, None));
        assert_eq!(last_id, Some(10));

        // Closing the popup reveals picture 10 again: still no reset.
        assert!(!sync_viewer_zoom_id(&mut last_id, true, Some(10)));
        assert_eq!(last_id, Some(10));

        // Switching to a different picture resets zoom and updates last_id.
        assert!(sync_viewer_zoom_id(&mut last_id, true, Some(20)));
        assert_eq!(last_id, Some(20));

        // Closing the viewer clears last_id and resets zoom.
        assert!(sync_viewer_zoom_id(&mut last_id, false, None));
        assert_eq!(last_id, None);
    }

    /// The key bar stays under the picture. A thumb that rolls on a key of it, or slides off, means
    /// the key.
    #[test]
    fn a_finger_that_comes_down_on_a_key_never_moves_or_changes_the_picture() {
        let rect = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0);
        let key = (200.0, 640.0);
        let as_it_was = |vz: &ViewerZoom| (vz.scale(), vz.pan_css());
        for zoomed in [false, true] {
            let mut vz = ViewerZoom::default();
            if zoomed {
                vz.finger_down(1, (150.0, 300.0), true, false, rect);
                vz.finger_down(2, (250.0, 300.0), false, false, rect);
                vz.move_to(2, 400.0, 300.0, rect);
                vz.up(2, 400.0, 300.0);
                vz.up(1, 150.0, 300.0);
            }
            assert_eq!(vz.is_zoomed(), zoomed);
            let before = as_it_was(&vz);
            // A roll on the key, and a slide to the side as far as for a swipe.
            for to in [
                (214.0, 641.0),
                (320.0, 641.0),
                (80.0, 641.0),
                (200.0, 300.0),
            ] {
                assert_eq!(vz.finger_down(3, key, true, true, rect), PinchStart::None);
                assert_eq!(vz.move_to(3, to.0, to.1, rect), ViewerMove::default());
                assert!(!vz.blocks_single_touch(), "{to:?}");
                assert_eq!(vz.up(3, to.0, to.1), ViewerUp::default());
                assert_eq!(as_it_was(&vz), before);
            }
            // A second finger ends what the first one held, wherever it comes down. Neither has the
            // picture then, whichever stays longer.
            for (second, on_a_key) in [((200.0, 300.0), false), ((100.0, 640.0), true)] {
                for longer in [3, 4] {
                    vz.finger_down(3, key, true, true, rect);
                    let started = vz.finger_down(4, second, false, on_a_key, rect);
                    assert_eq!(started, PinchStart::Started);
                    for pointer in [7 - longer, longer] {
                        assert_eq!(
                            vz.move_to(pointer, 20.0, 300.0, rect),
                            ViewerMove::default()
                        );
                        assert_eq!(vz.up(pointer, 20.0, 300.0), ViewerUp::default());
                    }
                    assert_eq!(as_it_was(&vz), before);
                }
            }
            // What a finger left behind whose lift was missed is not this one's, whose number it had.
            vz.finger_down(5, (100.0, 300.0), true, false, rect);
            vz.reset_for_primary(5);
            vz.finger_down(5, key, true, true, rect);
            assert_eq!(vz.move_to(5, 320.0, 640.0, rect), ViewerMove::default());
            assert_eq!(vz.up(5, 320.0, 640.0), ViewerUp::default());
            assert_eq!(as_it_was(&vz), before);
        }
    }

    /// One finger on the picture and the next one on the key bar below it are two on the picture.
    #[test]
    fn a_pinch_that_begins_on_the_picture_may_reach_onto_the_key_bar() {
        let rect = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0);
        let mut vz = ViewerZoom::default();
        let first = vz.finger_down(1, (200.0, 540.0), true, false, rect);
        assert_eq!(first, PinchStart::None);
        let second = vz.finger_down(2, (200.0, 640.0), false, true, rect);
        assert_eq!(second, PinchStart::Started);
        vz.move_to(1, 200.0, 340.0, rect);
        assert!(vz.is_zoomed());
    }

    #[test]
    fn viewer_swipe_classifier_and_zoom_gating() {
        // Pure classifier checks.
        assert_eq!(classify_viewer_swipe(60.0, 0.0), Some(ViewerSwipe::Older));
        assert_eq!(classify_viewer_swipe(-60.0, 0.0), Some(ViewerSwipe::Newer));
        assert_eq!(classify_viewer_swipe(48.0, 32.0), Some(ViewerSwipe::Older)); // ratio 1.5
        assert_eq!(
            classify_viewer_swipe(-48.0, -32.0),
            Some(ViewerSwipe::Newer)
        );
        assert_eq!(classify_viewer_swipe(47.9, 0.0), None); // too short
        assert_eq!(classify_viewer_swipe(60.0, 45.0), None); // diagonal (ratio 1.33 < 1.5)
        assert_eq!(classify_viewer_swipe(10.0, 120.0), None); // vertical
        assert_eq!(classify_viewer_swipe(f64::NAN, 0.0), None);
        assert_eq!(classify_viewer_swipe(f64::INFINITY, 0.0), None);

        let mut vz = ViewerZoom::default();
        let rect = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0);

        // 1. Swipe right at 1.0x -> Older (Left), suppresses tap.
        assert_eq!(vz.down(1, 100.0, 300.0, rect), PinchStart::None);
        let mv = vz.move_to(1, 190.0, 308.0, rect);
        assert!(mv.started_swipe && !mv.started_pan && !mv.changed);
        assert_eq!(
            vz.up(1, 190.0, 308.0),
            ViewerUp {
                suppress_tap: true,
                swipe: Some(ViewerSwipe::Older),
            }
        );

        // 2. Swipe left at 1.0x -> Newer (Right), suppresses tap.
        assert_eq!(vz.down(2, 280.0, 300.0, rect), PinchStart::None);
        vz.move_to(2, 200.0, 295.0, rect);
        assert_eq!(
            vz.up(2, 180.0, 295.0),
            ViewerUp {
                suppress_tap: true,
                swipe: Some(ViewerSwipe::Newer),
            }
        );

        // 3. Fast flick (down straight to up with no intermediate move_to) still classifies!
        assert_eq!(vz.down(3, 100.0, 300.0, rect), PinchStart::None);
        assert_eq!(
            vz.up(3, 200.0, 305.0),
            ViewerUp {
                suppress_tap: true,
                swipe: Some(ViewerSwipe::Older),
            }
        );

        // 4. Short tap (< MOVE_TOLERANCE_PX) keeps tap alive and NEVER swipes.
        assert_eq!(vz.down(4, 200.0, 300.0, rect), PinchStart::None);
        assert_eq!(vz.move_to(4, 205.0, 303.0, rect), ViewerMove::default());
        assert_eq!(
            vz.up(4, 205.0, 303.0),
            ViewerUp {
                suppress_tap: false,
                swipe: None,
            }
        );

        // 5. Vertical drag and cancelled horizontal drag NEVER swipe.
        assert_eq!(vz.down(5, 200.0, 200.0, rect), PinchStart::None);
        vz.move_to(5, 210.0, 380.0, rect);
        assert_eq!(
            vz.up(5, 210.0, 380.0),
            ViewerUp {
                suppress_tap: true,
                swipe: None,
            }
        );
        assert_eq!(vz.down(6, 100.0, 300.0, rect), PinchStart::None);
        vz.move_to(6, 220.0, 300.0, rect);
        vz.cancel(6);
        assert!(!vz.blocks_single_touch());
        assert_eq!(vz.up(6, 220.0, 300.0), ViewerUp::default());

        // 6. 2-finger pinch (even after finger 1 moved slightly before finger 2 landed) NEVER swipes.
        assert_eq!(vz.down(7, 150.0, 300.0, rect), PinchStart::None);
        vz.move_to(7, 175.0, 300.0, rect);
        assert_eq!(vz.down(8, 250.0, 300.0, rect), PinchStart::Started);
        vz.move_to(8, 350.0, 300.0, rect); // zoom in -> ~2.0x
        assert!(vz.is_zoomed());
        assert_eq!(vz.up(8, 350.0, 300.0), ViewerUp::default());
        assert_eq!(vz.up(7, 175.0, 300.0), ViewerUp::default());

        // 7. Horizontal 1-finger drag while zoomed (> 1.0x) PANS and NEVER triggers a step!
        assert!(vz.is_zoomed());
        assert_eq!(vz.down(9, 100.0, 300.0, rect), PinchStart::None);
        let pan = vz.move_to(9, 260.0, 300.0, rect);
        assert!(pan.changed && pan.started_pan && !pan.started_swipe);
        assert_eq!(
            vz.up(9, 260.0, 300.0),
            ViewerUp {
                suppress_tap: true,
                swipe: None,
            }
        );
        assert!(vz.pan_css().0 > 0.0, "zoomed horizontal drag must pan");

        // 8. Pinching back out to 1.0x does not swipe on lift, and the next fresh 1-finger swipe works.
        vz.down(10, 100.0, 300.0, rect);
        vz.down(11, 300.0, 300.0, rect);
        vz.move_to(11, 150.0, 300.0, rect); // ratio 0.25 -> snaps 1.0x
        assert!(!vz.is_zoomed());
        assert_eq!(vz.up(11, 150.0, 300.0), ViewerUp::default());
        assert_eq!(vz.up(10, 100.0, 300.0), ViewerUp::default());
        vz.down(12, 100.0, 300.0, rect);
        vz.move_to(12, 200.0, 300.0, rect);
        assert_eq!(
            vz.up(12, 200.0, 300.0),
            ViewerUp {
                suppress_tap: true,
                swipe: Some(ViewerSwipe::Older),
            }
        );
    }

    #[test]
    fn sync_viewer_zoom_generation_resets_immediately_on_step_and_preserves_over_popups() {
        let mut last_gen = None;
        assert!(!sync_viewer_zoom_generation(&mut last_gen, true, Some(1)));
        assert_eq!(last_gen, Some(1));
        // Covered by Palette or Help -> same generation -> zoom preserved.
        assert!(!sync_viewer_zoom_generation(&mut last_gen, true, Some(1)));
        // Stepped to another picture (even before its bitmap finishes loading) -> immediate reset!
        assert!(sync_viewer_zoom_generation(&mut last_gen, true, Some(2)));
        assert_eq!(last_gen, Some(2));
        // Closed -> resets and clears last_gen.
        assert!(sync_viewer_zoom_generation(&mut last_gen, false, None));
        assert_eq!(last_gen, None);
    }

    #[test]
    fn the_picture_of_an_entry_stepped_to_resets_nothing_more_when_it_comes() {
        let mut last = (None, None);
        let mut sync = |open, viewer_gen, active_id| {
            sync_viewer_zoom(&mut last.0, &mut last.1, open, viewer_gen, active_id)
        };
        assert!(!sync(true, Some(1), Some(10)));
        // Stepped: reset at once, while the next picture loads.
        assert!(sync(true, Some(2), None));
        // Its picture comes: no second reset.
        assert!(!sync(true, Some(2), Some(20)));
        // Covered by Palette or Help, then shown again: nothing.
        assert!(!sync(true, Some(2), None));
        assert!(!sync(true, Some(2), Some(20)));
        // Another picture within the same entry still resets.
        assert!(sync(true, Some(2), Some(21)));
        // Stepped to an entry whose picture is there in the same frame: one reset.
        assert!(sync(true, Some(3), Some(30)));
        assert!(!sync(true, Some(3), Some(30)));
        // Closed.
        assert!(sync(false, None, None));
        assert_eq!(last, (None, None));
    }

    #[test]
    fn a_swipe_back_begun_while_the_picture_stepped_to_loads_still_steps() {
        // What the shell does each frame: reset the zoom when told to.
        fn frame(
            vz: &mut ViewerZoom,
            last: &mut (Option<u64>, Option<u64>),
            viewer_gen: u64,
            active_id: Option<u64>,
        ) {
            if sync_viewer_zoom(&mut last.0, &mut last.1, true, Some(viewer_gen), active_id) {
                vz.reset();
            }
        }
        let mut vz = ViewerZoom::default();
        let rect = ViewerBox::from_rect(0.0, 20.0, 400.0, 600.0);
        let mut last = (None, None);
        // The newer picture is shown; a swipe right steps to the older one.
        frame(&mut vz, &mut last, 1, Some(10));
        vz.down(1, 100.0, 300.0, rect);
        vz.move_to(1, 190.0, 300.0, rect);
        assert_eq!(vz.up(1, 190.0, 300.0).swipe, Some(ViewerSwipe::Older));
        frame(&mut vz, &mut last, 2, None);
        // Its caption is there, its picture not yet: a swipe left begins.
        vz.down(2, 280.0, 300.0, rect);
        vz.move_to(2, 240.0, 300.0, rect);
        // The older picture comes while the finger is down.
        frame(&mut vz, &mut last, 2, Some(20));
        vz.move_to(2, 200.0, 300.0, rect);
        assert_eq!(
            vz.up(2, 180.0, 300.0).swipe,
            Some(ViewerSwipe::Newer),
            "the swipe back was cut off"
        );
    }
}
