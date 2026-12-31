//! Which cell a point is in, also on a border and beside the grid, and the buttons and modifiers.
//! The tests of the wheel, of one finger and of two use the same grid ([`GRID`]).

use super::*;

/// 80 by 24 cells of 9 by 18 pixels, 22 pixels below the page's top (the top bar).
pub(super) const GRID: Grid = Grid {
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
