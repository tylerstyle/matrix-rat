//! The mouse on the grid: the cell under a point, the buttons, the wheel
//! (docs/WEB-PHASE-2.md §2, "Keys and mouse").
//!
//! What a desktop's mouse needs for the demo (step 10). Touch (a tap, a long press, a
//! swipe) and the wheel's pixel and page modes are step 13's, which extends these.

use matrix_rat_engine::engine::{KeyModifiers, MouseButton, MouseEventKind};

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
        let measured = self.cell_width > 0.0 && self.cell_height > 0.0;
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

/// One step of the wheel, by the sign of `deltaY`: down is positive. Step 13 brings the
/// pixel and page modes to lines.
pub fn wheel(delta_y: f64) -> Option<MouseEventKind> {
    if delta_y > 0.0 {
        Some(MouseEventKind::ScrollDown)
    } else if delta_y < 0.0 {
        Some(MouseEventKind::ScrollUp)
    } else {
        None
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
    fn buttons_modifiers_and_the_wheel() {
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
        assert_eq!(wheel(3.0), Some(MouseEventKind::ScrollDown));
        assert_eq!(wheel(-120.0), Some(MouseEventKind::ScrollUp));
        assert_eq!(wheel(0.0), None);
    }
}
