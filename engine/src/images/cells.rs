//! How large a picture is on the screen, in cells of the terminal: as large as it is, at most as large as
//! its place, and in its own shape.

/// The largest picture drawn between messages, in cells.
pub const MAX_COLS: u16 = 40;

pub const MAX_ROWS: u16 = 12;

/// A sticker is a small picture: it gets less room than a photo.
pub(super) const STICKER_MAX_CELLS: (u16, u16) = (18, 7);

/// Space kept for a picture whose size is not known yet.
pub(super) const UNKNOWN_CELLS: (u16, u16) = (24, 8);

/// Columns and rows a custom emoji's picture takes in a line of text or on a reaction:
/// the width of an ordinary emoji, so lines keep their layout.
pub const EMOTE_CELLS: (u16, u16) = (2, 1);

/// The cells a picture of `pixels` takes when it must fit into `max` cells: scaled down
/// to fit, proportions kept, never scaled up.
pub fn fit_cells(pixels: (u32, u32), font: (u16, u16), max: (u16, u16)) -> (u16, u16) {
    let (max_cols, max_rows) = (max.0.max(1), max.1.max(1));
    let (width, height) = (f64::from(pixels.0.max(1)), f64::from(pixels.1.max(1)));
    let (font_width, font_height) = (f64::from(font.0.max(1)), f64::from(font.1.max(1)));
    let scale = (f64::from(max_cols) * font_width / width)
        .min(f64::from(max_rows) * font_height / height)
        .min(1.0);
    // A hair is taken off so that an exact fit does not round up to one more cell.
    let cells = |pixels: f64, cell: f64, max: u16| {
        ((pixels * scale / cell) - 1e-6)
            .ceil()
            .clamp(1.0, f64::from(max)) as u16
    };
    (
        cells(width, font_width, max_cols),
        cells(height, font_height, max_rows),
    )
}

/// How many of the rows of `size` cells a picture of `pixels` covers completely: it is
/// scaled to fit into them, from their top left corner on. The last row is often covered
/// in part only.
pub fn rows_covered(pixels: (u32, u32), font: (u16, u16), size: (u16, u16)) -> u16 {
    let (width, height) = (f64::from(pixels.0.max(1)), f64::from(pixels.1.max(1)));
    let (row, rows) = (f64::from(font.1.max(1)), f64::from(size.1));
    let scale = (f64::from(size.0) * f64::from(font.0) / width).min(rows * row / height);
    ((height * scale).round() / row).floor().min(rows) as u16
}

/// The most cells a picture may take between messages in a pane this wide.
pub fn inline_limit(width: usize) -> (u16, u16) {
    let cols = MAX_COLS
        .min(u16::try_from(width).unwrap_or(u16::MAX))
        .max(1);
    // A narrow pane also gets less height, or one picture would fill the screen.
    (cols, MAX_ROWS.min((cols / 3).max(3)))
}

#[cfg(test)]
mod tests;
