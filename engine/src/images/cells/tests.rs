use image::{Rgba, RgbaImage};

use super::{fit_cells, inline_limit, rows_covered};
use crate::images::store;

#[test]
fn pictures_fit_their_box_and_keep_their_shape() {
    let font = (10, 20);
    // Smaller than the box: natural size, never scaled up.
    assert_eq!(fit_cells((320, 200), font, (40, 12)), (32, 10));
    assert_eq!(fit_cells((16, 16), font, (40, 12)), (2, 1));
    // Landscape: limited by the width or by the height, whichever comes first.
    assert_eq!(fit_cells((4000, 1000), font, (40, 12)), (40, 5));
    assert_eq!(fit_cells((800, 600), font, (40, 12)), (32, 12));
    // Portrait: limited by the height.
    assert_eq!(fit_cells((600, 2400), font, (40, 12)), (6, 12));
    // Extreme shapes still get at least one cell each way.
    assert_eq!(fit_cells((10_000, 10), font, (40, 12)), (40, 1));
    assert_eq!(fit_cells((1, 100_000), font, (40, 12)), (1, 12));
    // Nonsense input does not panic or return nothing.
    assert_eq!(fit_cells((0, 0), (0, 0), (0, 0)), (1, 1));
    // A different font changes the cell count, not the shape on screen.
    assert_eq!(fit_cells((320, 200), (8, 16), (40, 12)), (39, 12));
    assert_eq!(fit_cells((320, 320), (8, 16), (40, 12)), (24, 12));
}

#[test]
fn narrow_panes_get_smaller_pictures() {
    assert_eq!(inline_limit(100), (40, 12));
    assert_eq!(inline_limit(40), (40, 12));
    assert_eq!(inline_limit(30), (30, 10));
    assert_eq!(inline_limit(12), (12, 4));
    assert_eq!(inline_limit(0), (1, 3));
}

/// Counted in the picture as it is sent: the rows without a transparent rest below it.
#[test]
fn the_rows_a_picture_covers_completely_are_those_it_fills() {
    let limit = (40, 12);
    for font in [(8, 16), (10, 20), (10, 22), (10, 24), (17, 34)] {
        for pixels in [
            (240, 160),
            (320, 240),
            (480, 270),
            (90, 400),
            (33, 21),
            (5, 3),
        ] {
            let size = fit_cells(pixels, font, limit);
            let picture = RgbaImage::from_pixel(pixels.0, pixels.1, Rgba([9, 9, 9, 255]));
            let cells = store::pixels_of_cells(size, font);
            let sent = store::fit_to_pixels(&picture.into(), cells).into_rgba8();
            let filled = (0..size.1).take_while(|row| {
                let last = u32::from(row + 1) * u32::from(font.1) - 1;
                sent.get_pixel(0, last).0[3] == 255
            });
            let filled = u16::try_from(filled.count()).unwrap();
            let case = format!("{pixels:?} in cells of {font:?}");
            assert_eq!(rows_covered(pixels, font, size), filled, "{case}");
        }
    }
    // As it was seen: 240 by 160 pixels end a quarter into their eighth row.
    assert_eq!(rows_covered((240, 160), (10, 22), (24, 8)), 7);
    assert_eq!(rows_covered((0, 0), (0, 0), (0, 0)), 0);
}
