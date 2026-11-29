//! The mouse, wheel and touch on the grid: the cell under a point, the buttons, the wheel
//! (pixel, line and page modes brought to lines) and touch gestures (tap, long press,
//! vertical swipe) (docs/WEB-PHASE-2.md §2, "Keys and mouse").

use matrix_rat_engine::engine::{KeyModifiers, MouseButton, MouseEventKind};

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

/// Maximum scroll events emitted from one wheel or touch-move event.
const MAX_SCROLL_STEPS: usize = 24;
/// Rounding tolerance when turning accumulated fractional lines into whole steps so exact
/// multiples like `-100/18 - 8/18` do not fall short of `1.0` due to binary float rounding.
const FLOAT_EPS: f64 = 1e-9;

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
            ((x - self.left) / self.cell_width).floor(),
            ((y - self.top) / self.cell_height).floor(),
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
/// into whole line scroll steps.
#[derive(Debug, Default, Clone, Copy)]
pub struct WheelScroll {
    remainder: f64,
}

impl WheelScroll {
    /// Feeds one wheel event and returns the direction and number of scroll events to
    /// emit, if at least one whole line was accumulated.
    pub fn feed(
        &mut self,
        delta_y: f64,
        delta_mode: u32,
        grid: &Grid,
    ) -> Option<(MouseEventKind, usize)> {
        let lines = wheel_lines(delta_y, delta_mode, grid);
        if !lines.is_finite() || lines == 0.0 {
            return None;
        }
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
        let steps = (whole as usize).min(MAX_SCROLL_STEPS);
        let kind = if sign > 0.0 {
            MouseEventKind::ScrollDown
        } else {
            MouseEventKind::ScrollUp
        };
        Some((kind, steps))
    }
}

/// What a touch gesture asks the shell to deliver to the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchEffect {
    /// A short tap: left click (`Down` + `Up`) at `cell`.
    Tap { cell: (u16, u16) },
    /// A long press (held for [`LONG_PRESS_MS`] within [`MOVE_TOLERANCE_PX`]): right
    /// click (`Down` + `Up`) at `cell`, opening the context menu.
    LongPress { cell: (u16, u16) },
    /// A vertical swipe: `steps` scroll events at `cell`.
    Swipe {
        kind: MouseEventKind,
        steps: usize,
        cell: (u16, u16),
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum TouchPhase {
    /// Finger down and still within [`MOVE_TOLERANCE_PX`] of start.
    Pending { generation: u64 },
    /// Long press already fired: ignore further movement and the final lift.
    LongPressed,
    /// Moved at least [`MOVE_TOLERANCE_PX`]: vertical swipe scrolling, one step per cell
    /// height moved, without inertia.
    Swiping { remainder_y: f64 },
}

#[derive(Debug, Clone, Copy)]
struct ActiveTouch {
    pointer: i32,
    start_x: f64,
    start_y: f64,
    last_y: f64,
    start_cell: (u16, u16),
    phase: TouchPhase,
}

/// Pure state machine for a single active touch pointer: tap, 500 ms long press, and
/// vertical swipe scrolling. Any second finger while one is active is ignored.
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

    /// Starts tracking a touch at `(x, y)` inside `grid`. Returns the gesture's
    /// generation token for the 500 ms long-press timer, or `None` if another touch is
    /// already active or the point lies outside `grid`.
    pub fn down(&mut self, pointer: i32, x: f64, y: f64, grid: &Grid) -> Option<u64> {
        if self.active.is_some() {
            return None;
        }
        let start_cell = grid.cell_at(x, y)?;
        self.next_generation = self.next_generation.wrapping_add(1);
        let generation = self.next_generation;
        self.active = Some(ActiveTouch {
            pointer,
            start_x: x,
            start_y: y,
            last_y: y,
            start_cell,
            phase: TouchPhase::Pending { generation },
        });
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
                active.phase = TouchPhase::LongPressed;
                Some(TouchEffect::LongPress {
                    cell: active.start_cell,
                })
            }
            TouchPhase::Pending { .. } | TouchPhase::LongPressed | TouchPhase::Swiping { .. } => {
                None
            }
        }
    }

    /// Tracks movement of the active touch. Staying within [`MOVE_TOLERANCE_PX`] keeps a
    /// pending tap / long press alive; moving further cancels it and emits one scroll
    /// event per cell height moved (natural scrolling: finger down scrolls up, finger up
    /// scrolls down).
    pub fn move_to(&mut self, pointer: i32, x: f64, y: f64, grid: &Grid) -> Option<TouchEffect> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let active = self.active.as_mut()?;
        if active.pointer != pointer {
            return None;
        }
        let (dy, mut remainder_y) = match active.phase {
            TouchPhase::LongPressed => return None,
            TouchPhase::Pending { .. } => {
                let dx = x - active.start_x;
                let dy_start = y - active.start_y;
                if dx.hypot(dy_start) < MOVE_TOLERANCE_PX {
                    return None;
                }
                active.last_y = y;
                (dy_start, 0.0)
            }
            TouchPhase::Swiping { remainder_y } => {
                let dy = y - active.last_y;
                active.last_y = y;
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
                let steps = (whole as usize).min(MAX_SCROLL_STEPS);
                // Natural scrolling: dragging the finger down reveals older content
                // above (ScrollUp); dragging up reveals newer content below (ScrollDown).
                let kind = if sign > 0.0 {
                    MouseEventKind::ScrollUp
                } else {
                    MouseEventKind::ScrollDown
                };
                // Keep scrolling the pane where the swipe began even if the finger drifts
                // into the composer or across the sidebar border.
                Some(TouchEffect::Swipe {
                    kind,
                    steps,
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

    /// Ends the active touch. Emits [`TouchEffect::Tap`] only if it neither moved into a
    /// swipe nor already triggered a long press.
    pub fn up(&mut self, pointer: i32) -> Option<TouchEffect> {
        if !self.tracks(pointer) {
            return None;
        }
        let active = self.active.take()?;
        match active.phase {
            TouchPhase::Pending { .. } => Some(TouchEffect::Tap {
                cell: active.start_cell,
            }),
            TouchPhase::LongPressed | TouchPhase::Swiping { .. } => None,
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
    fn wheel_scroll_accumulates_trackpad_pixels_and_resets_on_reversal() {
        let mut wheel = WheelScroll::default();
        // Three 6 px ticks on an 18 px cell add up to one line down.
        assert_eq!(wheel.feed(6.0, DELTA_PIXEL, &GRID), None);
        assert_eq!(wheel.feed(6.0, DELTA_PIXEL, &GRID), None);
        assert_eq!(
            wheel.feed(6.0, DELTA_PIXEL, &GRID),
            Some((MouseEventKind::ScrollDown, 1))
        );
        // A 100 px desktop notch emits 5 lines and keeps the 10 px remainder.
        assert_eq!(
            wheel.feed(-100.0, DELTA_PIXEL, &GRID),
            Some((MouseEventKind::ScrollUp, 5))
        );
        // Another -8 px finishes the 6th line.
        assert_eq!(
            wheel.feed(-8.0, DELTA_PIXEL, &GRID),
            Some((MouseEventKind::ScrollUp, 1))
        );
        // Reversing direction discards any leftover fractional remainder.
        assert_eq!(wheel.feed(-12.0, DELTA_PIXEL, &GRID), None);
        assert_eq!(wheel.feed(12.0, DELTA_PIXEL, &GRID), None);
        assert_eq!(
            wheel.feed(6.0, DELTA_PIXEL, &GRID),
            Some((MouseEventKind::ScrollDown, 1))
        );
        // Line and page modes emit whole steps, capped at MAX_SCROLL_STEPS.
        assert_eq!(
            wheel.feed(3.0, DELTA_LINE, &GRID),
            Some((MouseEventKind::ScrollDown, 3))
        );
        assert_eq!(
            wheel.feed(-2.0, DELTA_PAGE, &GRID),
            Some((MouseEventKind::ScrollUp, MAX_SCROLL_STEPS))
        );
    }

    #[test]
    fn touch_tap_and_small_jitter() {
        let mut touch = TouchGesture::default();
        assert!(!touch.is_active());
        // Outside the grid is ignored.
        assert_eq!(touch.down(1, 10.0, 5.0, &GRID), None);
        assert!(!touch.is_active());

        let token = touch.down(1, 45.0, 76.0, &GRID).unwrap();
        assert!(touch.is_active());
        assert!(touch.tracks(1));
        // Small movement (< 10 px) keeps the tap alive.
        assert_eq!(touch.move_to(1, 50.0, 81.0, &GRID), None);
        assert_eq!(touch.up(1), Some(TouchEffect::Tap { cell: (5, 3) }));
        assert!(!touch.is_active());
        // A stale timer firing after lift does nothing.
        assert_eq!(touch.long_press(1, token), None);
    }

    #[test]
    fn touch_long_press_fires_once_and_suppresses_tap_and_swipe() {
        let mut touch = TouchGesture::default();
        let token = touch.down(7, 90.0, 112.0, &GRID).unwrap();
        // Slight jitter (< 10 px) still allows long press.
        assert_eq!(touch.move_to(7, 93.0, 115.0, &GRID), None);
        // Wrong pointer or wrong generation is ignored.
        assert_eq!(touch.long_press(8, token), None);
        assert_eq!(touch.long_press(7, token + 1), None);
        assert_eq!(
            touch.long_press(7, token),
            Some(TouchEffect::LongPress { cell: (10, 5) })
        );
        // Moving or lifting after long press does not swipe or tap.
        assert_eq!(touch.move_to(7, 90.0, 200.0, &GRID), None);
        assert_eq!(touch.up(7), None);
        assert!(!touch.is_active());
    }

    #[test]
    fn touch_move_cancels_long_press_and_swipes_by_cell_heights() {
        let mut touch = TouchGesture::default();
        let token = touch.down(2, 100.0, 200.0, &GRID).unwrap();
        // Moving >= 10 px enters swipe mode; 12 px < 18 px cell height so no scroll yet.
        assert_eq!(touch.move_to(2, 100.0, 212.0, &GRID), None);
        // Long press is now cancelled.
        assert_eq!(touch.long_press(2, token), None);
        // 6 px more down = 18 px total -> 1 ScrollUp (natural scrolling) at start_cell.
        assert_eq!(
            touch.move_to(2, 100.0, 218.0, &GRID),
            Some(TouchEffect::Swipe {
                kind: MouseEventKind::ScrollUp,
                steps: 1,
                cell: (11, 9),
            })
        );
        // 36 px more down (drifting horizontally too) -> 2 ScrollUp steps still at start_cell.
        assert_eq!(
            touch.move_to(2, 10.0, 254.0, &GRID),
            Some(TouchEffect::Swipe {
                kind: MouseEventKind::ScrollUp,
                steps: 2,
                cell: (11, 9),
            })
        );
        // Dragging up 54 px -> 3 ScrollDown steps still at start_cell.
        assert_eq!(
            touch.move_to(2, 10.0, 200.0, &GRID),
            Some(TouchEffect::Swipe {
                kind: MouseEventKind::ScrollDown,
                steps: 3,
                cell: (11, 9),
            })
        );
        // Lifting after a swipe does not tap.
        assert_eq!(touch.up(2), None);
        assert!(!touch.is_active());
    }

    #[test]
    fn second_finger_is_ignored_and_cancel_clears() {
        let mut touch = TouchGesture::default();
        let token = touch.down(1, 50.0, 60.0, &GRID).unwrap();
        // A second finger is ignored completely.
        assert_eq!(touch.down(2, 150.0, 160.0, &GRID), None);
        assert_eq!(touch.move_to(2, 150.0, 260.0, &GRID), None);
        assert_eq!(touch.up(2), None);
        assert!(!touch.cancel(2));
        assert!(touch.tracks(1));

        // Cancelling the tracked finger clears state and invalidates its timer.
        assert!(touch.cancel(1));
        assert!(!touch.is_active());
        assert_eq!(touch.long_press(1, token), None);
        assert_eq!(touch.up(1), None);

        // A new touch gets a fresh token; the old token cannot fire it.
        let token2 = touch.down(1, 50.0, 60.0, &GRID).unwrap();
        assert_ne!(token, token2);
        assert_eq!(touch.long_press(1, token), None);
        // Clearing (e.g. window blur / hidden tab) drops the touch and invalidates its timer.
        touch.clear();
        assert!(!touch.is_active());
        assert_eq!(touch.long_press(1, token2), None);

        let token3 = touch.down(1, 50.0, 60.0, &GRID).unwrap();
        assert_eq!(
            touch.long_press(1, token3),
            Some(TouchEffect::LongPress { cell: (5, 2) })
        );
    }
}
