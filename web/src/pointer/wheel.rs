//! The wheel. A browser says how far it was turned in pixels, in lines or in pages, and
//! [`wheel_lines`] brings each to lines. A trackpad sends many small steps: [`WheelScroll`] adds
//! them up until they make a whole line.

use super::{FLOAT_EPS, Grid, MAX_SCROLL_STEPS};

/// `WheelEvent.DOM_DELTA_PIXEL`: `deltaY` is in CSS pixels.
pub const DELTA_PIXEL: u32 = 0;
/// `WheelEvent.DOM_DELTA_LINE`: `deltaY` is in lines.
pub const DELTA_LINE: u32 = 1;
/// `WheelEvent.DOM_DELTA_PAGE`: `deltaY` is in pages (grid height).
pub const DELTA_PAGE: u32 = 2;

/// Desktop mouse-wheel / trackpad gain multiplier (`1.0` = ~5 rows per 100 px Chromium
/// notch, 3 rows per Firefox line-mode notch; single tunable constant, no Settings bloat).
pub const WHEEL_GAIN: f64 = 1.0;
/// Idle pause (`ms`) after which [`WheelScroll`] resets any leftover fractional pixel
/// remainder so the next scroll gesture starts cleanly.
pub const WHEEL_PAUSE_MS: f64 = 250.0;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer::tests::GRID;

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
}
