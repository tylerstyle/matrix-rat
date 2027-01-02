//! The mouse, the wheel and fingers on the grid: from where something is on the page, and when, to
//! what it means. Nothing here touches the page, so it is tested natively. The listeners are in
//! `listen/pointers.rs` and `listen/fingers.rs`; what a key of the key bar does that is held is in
//! `bar_hold.rs`. (How it was planned: docs/developers/WEB-PHASE-2.md §2, "Keys and mouse".)
//!
//! | File | Holds |
//! |---|---|
//! | `pointer/wheel.rs` | the wheel and the trackpad, brought to lines |
//! | `pointer/touch.rs` | one finger: a tap, a long press, a swipe up or down |
//! | `pointer/glide.rs` | how the scrolling goes on by itself after a quick swipe |
//! | `pointer/pinch.rs` | two fingers, which make the text larger or smaller |
//! | `pointer/viewer.rs` | fingers on the picture viewer: zoom, moving the picture, a swipe to another one |
//! | `pointer/viewer/reset.rs` | when the zoom of the viewer begins anew |
//!
//! In here: the cell under a point ([`Grid`]), the buttons and the modifiers, and what several of
//! the files need.

mod glide;
mod pinch;
mod touch;
mod viewer;
mod wheel;

use matrix_rat_engine::engine::{KeyModifiers, MouseButton};

pub use glide::{GLIDE_STOP_VELOCITY, GLIDE_TAU_MS, MAX_GLIDE_VELOCITY, ScrollGlide, ends_glide};
pub use pinch::{MIN_PINCH_SPAN_PX, PINCH_STEP_RATIO, PinchStart, PinchZoom};
pub use touch::{
    GLIDE_VELOCITY_GAIN, KEYBAR_LONG_PRESS_MS, LONG_PRESS_MS, MIN_GLIDE_VELOCITY, TouchEffect,
    TouchFor, TouchGesture,
};
pub use viewer::{
    VIEWER_SWIPE_MIN_PX, VIEWER_SWIPE_RATIO, VIEWER_ZOOM_MAX, VIEWER_ZOOM_MIN, VIEWER_ZOOM_SNAP,
    ViewerBox, ViewerMove, ViewerSwipe, ViewerUp, ViewerZoom, classify_viewer_swipe,
    sync_viewer_zoom, sync_viewer_zoom_generation, sync_viewer_zoom_id,
};
pub use wheel::{
    DELTA_LINE, DELTA_PAGE, DELTA_PIXEL, WHEEL_GAIN, WHEEL_PAUSE_MS, WheelScroll, wheel_lines,
};

/// Maximum finger travel (CSS pixels) before a touch stops being a tap / long press and
/// becomes a swipe.
pub const MOVE_TOLERANCE_PX: f64 = 10.0;

/// Maximum scroll lines emitted from one wheel or touch-move event.
const MAX_SCROLL_STEPS: i16 = 24;

/// How far above or left of a cell a point still counts as in it, in CSS pixels. What is measured of
/// the grid is a little off in its last digits, times the number of rows, and on a phone a finger is
/// often exactly on a border: both lie on whole pixels of its finer screen.
const BORDER_PX: f64 = 0.01;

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

#[cfg(test)]
mod tests;
