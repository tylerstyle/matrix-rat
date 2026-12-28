//! Pure half-block picture renderer: pictures for targets without `ratatui-image` (the
//! browser), and everywhere the blurred preview of a picture that is not there yet
//! ([`super::blurhash`]).
//!
//! Each cell holds two vertically stacked pixels using Unicode block elements:
//! - both opaque: `▀` (upper pixel as foreground, lower pixel as background)
//! - upper opaque, lower transparent: `▀` (upper as foreground, underlying background kept)
//! - upper transparent, lower opaque: `▄` (lower as foreground, underlying background kept)
//! - both transparent: ` ` (underlying background kept)
//!
//! Every emitted symbol is a single grapheme (`"▀"`, `"▄"`, or `" "`), never `<`, so
//! it is safe in a cell of the browser's grid, too (`docs/developers/WEB-PHASE-2.md` §2).

use std::borrow::Cow;

use image::imageops::{FilterType, resize, thumbnail};
use image::{DynamicImage, RgbaImage};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use crate::theme::Theme;

/// Pixels with alpha strictly below this are treated as transparent so stickers and icons
/// blend cleanly against the active theme's background (dark or light).
const ALPHA_CUTOFF: u8 = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Glyph {
    Upper,
    Lower,
    Space,
}

impl Glyph {
    const fn symbol(self) -> &'static str {
        match self {
            Self::Upper => "▀",
            Self::Lower => "▄",
            Self::Space => " ",
        }
    }
}

/// One pre-rendered cell of a half-block picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HalfblockCell {
    glyph: Glyph,
    fg: Option<[u8; 3]>,
    bg: Option<[u8; 3]>,
}

/// A picture pre-rendered into half-block cells for one `(cols, rows)` cell size.
///
/// Cached inside `ImageStore` per picture and cell size so redrawing and scrolling across
/// pictures performs only cell copies, with zero decoding or resizing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HalfblockGrid {
    cols: u16,
    rows: u16,
    cells: Vec<HalfblockCell>,
}

impl HalfblockGrid {
    /// Scales `pixels` to `cols` × `(2 * rows)` pixels and encodes each vertical pixel pair
    /// into a half-block cell. Returns `None` if either cell dimension is zero.
    pub fn encode(pixels: &DynamicImage, size: (u16, u16)) -> Option<Self> {
        let (cols, rows) = size;
        if cols == 0 || rows == 0 {
            return None;
        }
        let target_w = u32::from(cols);
        let target_h = u32::from(rows) * 2;

        // Avoid cloning the underlying buffer when `decode()` already gave us RGBA8.
        let src: Cow<'_, RgbaImage> = match pixels.as_rgba8() {
            Some(rgba) => Cow::Borrowed(rgba),
            None => Cow::Owned(pixels.to_rgba8()),
        };

        let scaled: Cow<'_, RgbaImage> = if src.width() == target_w && src.height() == target_h {
            src
        } else if target_w <= src.width() && target_h <= src.height() {
            // Single-pass box/area downscaling: fast on the browser's single thread and
            // free of aliasing artefacts at thumbnail cell sizes.
            Cow::Owned(thumbnail(src.as_ref(), target_w, target_h))
        } else {
            Cow::Owned(resize(
                src.as_ref(),
                target_w,
                target_h,
                FilterType::Triangle,
            ))
        };

        let cols_usize = usize::from(cols);
        let rows_usize = usize::from(rows);
        let mut cells = Vec::with_capacity(cols_usize * rows_usize);
        // RGBA pixels, `cols` to a row; the scaled picture has all `2 * rows` rows, and a
        // pixel it had not would read as transparent.
        let pixels = scaled.as_raw().as_chunks::<4>().0;
        let pixel = |row: usize, col: usize| {
            pixels
                .get(row * cols_usize + col)
                .copied()
                .unwrap_or_default()
        };

        for row in 0..rows_usize {
            for col in 0..cols_usize {
                let [ur, ug, ub, ua] = pixel(row * 2, col);
                let [lr, lg, lb, la] = pixel(row * 2 + 1, col);
                let upper_opaque = ua >= ALPHA_CUTOFF;
                let lower_opaque = la >= ALPHA_CUTOFF;
                let cell = match (upper_opaque, lower_opaque) {
                    (true, true) => HalfblockCell {
                        glyph: Glyph::Upper,
                        fg: Some([ur, ug, ub]),
                        bg: Some([lr, lg, lb]),
                    },
                    (true, false) => HalfblockCell {
                        glyph: Glyph::Upper,
                        fg: Some([ur, ug, ub]),
                        bg: None,
                    },
                    (false, true) => HalfblockCell {
                        glyph: Glyph::Lower,
                        fg: Some([lr, lg, lb]),
                        bg: None,
                    },
                    (false, false) => HalfblockCell {
                        glyph: Glyph::Space,
                        fg: None,
                        bg: None,
                    },
                };
                cells.push(cell);
            }
        }

        Some(Self { cols, rows, cells })
    }

    /// Cell dimensions `(cols, rows)` this grid was encoded for.
    #[cfg(test)]
    pub fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// Approximate heap footprint in bytes, accounted for in `ImageStore`'s cache limit.
    #[cfg(any(target_family = "wasm", test))]
    pub fn bytes(&self) -> usize {
        self.cells.len() * std::mem::size_of::<HalfblockCell>()
    }

    /// Writes the visible slice of this grid into `buffer` at `area`, skipping the first
    /// `skip` rows (cropped off the top of the viewport) and clipping to `area` and `self`.
    pub fn render(&self, area: Rect, skip: u16, buffer: &mut Buffer, theme: &Theme) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let cols_usize = usize::from(self.cols);
        let rows_usize = usize::from(self.rows);
        let visible_cols = area.width.min(self.cols);

        for dy in 0..area.height {
            let Some(src_row) = usize::from(skip).checked_add(usize::from(dy)) else {
                break;
            };
            if src_row >= rows_usize {
                break;
            }
            let row_start = src_row * cols_usize;
            let dst_y = area.y + dy;
            for dx in 0..visible_cols {
                let Some(&hb) = self.cells.get(row_start + usize::from(dx)) else {
                    break;
                };
                let Some(cell) = buffer.cell_mut((area.x + dx, dst_y)) else {
                    continue;
                };
                cell.set_symbol(hb.glyph.symbol());
                cell.modifier = Modifier::empty();
                match hb.fg {
                    Some([r, g, b]) => {
                        cell.set_fg(theme.color(r, g, b));
                    }
                    None => {
                        cell.set_fg(Color::Reset);
                    }
                }
                if let Some([r, g, b]) = hb.bg {
                    cell.set_bg(theme.color(r, g, b));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use image::Rgba;
    use ratatui::style::Style;
    use unicode_segmentation::UnicodeSegmentation;

    use super::*;
    use crate::images::demo_picture;
    use crate::theme::DEFAULT_THEME;

    fn truecolor_theme() -> Theme {
        Theme::builtin(DEFAULT_THEME).unwrap()
    }

    #[test]
    fn zero_dimensions_return_none() {
        let img = demo_picture(16, 16);
        assert!(HalfblockGrid::encode(&img, (0, 0)).is_none());
        assert!(HalfblockGrid::encode(&img, (0, 5)).is_none());
        assert!(HalfblockGrid::encode(&img, (5, 0)).is_none());
    }

    #[test]
    fn encodes_upper_pixel_as_fg_and_lower_pixel_as_bg() {
        let mut rgba = RgbaImage::new(2, 4);
        // Column 0, row 0: red over blue
        rgba.put_pixel(0, 0, Rgba([200, 10, 20, 255]));
        rgba.put_pixel(0, 1, Rgba([10, 20, 220, 255]));
        // Column 1, row 0: green over yellow
        rgba.put_pixel(1, 0, Rgba([30, 180, 40, 255]));
        rgba.put_pixel(1, 1, Rgba([240, 230, 50, 255]));
        // Column 0, row 1: identical colour top and bottom
        rgba.put_pixel(0, 2, Rgba([90, 90, 90, 255]));
        rgba.put_pixel(0, 3, Rgba([90, 90, 90, 255]));
        // Column 1, row 1: white over black
        rgba.put_pixel(1, 2, Rgba([255, 255, 255, 255]));
        rgba.put_pixel(1, 3, Rgba([0, 0, 0, 255]));

        let grid = HalfblockGrid::encode(&DynamicImage::ImageRgba8(rgba), (2, 2)).unwrap();
        assert_eq!(grid.size(), (2, 2));
        assert!(grid.bytes() > 0);

        let area = Rect::new(0, 0, 2, 2);
        let mut buf = Buffer::empty(area);
        let theme = truecolor_theme();
        grid.render(area, 0, &mut buf, &theme);

        assert_eq!(buf[(0, 0)].symbol(), "▀");
        assert_eq!(buf[(0, 0)].fg, Color::Rgb(200, 10, 20));
        assert_eq!(buf[(0, 0)].bg, Color::Rgb(10, 20, 220));

        assert_eq!(buf[(1, 0)].symbol(), "▀");
        assert_eq!(buf[(1, 0)].fg, Color::Rgb(30, 180, 40));
        assert_eq!(buf[(1, 0)].bg, Color::Rgb(240, 230, 50));

        assert_eq!(buf[(0, 1)].symbol(), "▀");
        assert_eq!(buf[(0, 1)].fg, Color::Rgb(90, 90, 90));
        assert_eq!(buf[(0, 1)].bg, Color::Rgb(90, 90, 90));

        assert_eq!(buf[(1, 1)].symbol(), "▀");
        assert_eq!(buf[(1, 1)].fg, Color::Rgb(255, 255, 255));
        assert_eq!(buf[(1, 1)].bg, Color::Rgb(0, 0, 0));
    }

    #[test]
    fn transparent_pixels_preserve_underlying_theme_background() {
        let mut rgba = RgbaImage::new(3, 2);
        // Col 0: both transparent (below cutoff)
        rgba.put_pixel(0, 0, Rgba([255, 0, 0, 0]));
        rgba.put_pixel(0, 1, Rgba([0, 255, 0, 127]));
        // Col 1: upper opaque, lower transparent
        rgba.put_pixel(1, 0, Rgba([10, 200, 30, 255]));
        rgba.put_pixel(1, 1, Rgba([0, 0, 0, 0]));
        // Col 2: upper transparent, lower opaque
        rgba.put_pixel(2, 0, Rgba([0, 0, 0, 10]));
        rgba.put_pixel(2, 1, Rgba([40, 50, 240, 200]));

        let grid = HalfblockGrid::encode(&DynamicImage::ImageRgba8(rgba), (3, 1)).unwrap();
        let area = Rect::new(0, 0, 3, 1);
        let mut buf = Buffer::empty(area);
        let theme_bg = Color::Rgb(250, 244, 230);
        buf.set_style(area, Style::new().bg(theme_bg).add_modifier(Modifier::BOLD));

        grid.render(area, 0, &mut buf, &truecolor_theme());

        // Both transparent: space, theme background kept, bold modifier cleared.
        assert_eq!(buf[(0, 0)].symbol(), " ");
        assert_eq!(buf[(0, 0)].bg, theme_bg);
        assert!(buf[(0, 0)].modifier.is_empty());

        // Upper opaque only: ▀ with fg, theme background kept.
        assert_eq!(buf[(1, 0)].symbol(), "▀");
        assert_eq!(buf[(1, 0)].fg, Color::Rgb(10, 200, 30));
        assert_eq!(buf[(1, 0)].bg, theme_bg);
        assert!(buf[(1, 0)].modifier.is_empty());

        // Lower opaque only: ▄ with fg, theme background kept.
        assert_eq!(buf[(2, 0)].symbol(), "▄");
        assert_eq!(buf[(2, 0)].fg, Color::Rgb(40, 50, 240));
        assert_eq!(buf[(2, 0)].bg, theme_bg);
        assert!(buf[(2, 0)].modifier.is_empty());
    }

    #[test]
    fn cropping_skip_and_clipping_draw_only_the_visible_slice() {
        // 4 columns × 6 cell rows = 4 × 12 pixels, each cell row has a distinct red channel.
        let mut rgba = RgbaImage::new(4, 12);
        for row in 0..6u32 {
            for x in 0..4u32 {
                rgba.put_pixel(x, row * 2, Rgba([(row * 40) as u8, 10, 20, 255]));
                rgba.put_pixel(x, row * 2 + 1, Rgba([(row * 40 + 20) as u8, 30, 40, 255]));
            }
        }
        let grid = HalfblockGrid::encode(&DynamicImage::ImageRgba8(rgba), (4, 6)).unwrap();
        let theme = truecolor_theme();

        // Render rows 2..5 clipped to 3 columns inside a larger buffer at offset (2, 1).
        let mut buf = Buffer::empty(Rect::new(0, 0, 8, 6));
        grid.render(Rect::new(2, 1, 3, 3), 2, &mut buf, &theme);

        // Cells outside the target area remain untouched.
        assert_eq!(buf[(1, 1)].symbol(), " ");
        assert_eq!(buf[(5, 1)].symbol(), " ");
        assert_eq!(buf[(2, 0)].symbol(), " ");
        assert_eq!(buf[(2, 4)].symbol(), " ");

        // Row dy=0 corresponds to src_row=2 (r=80 over r=100); dy=2 -> src_row=4 (r=160 over 180).
        assert_eq!(buf[(2, 1)].fg, Color::Rgb(80, 10, 20));
        assert_eq!(buf[(2, 1)].bg, Color::Rgb(100, 30, 40));
        assert_eq!(buf[(4, 3)].fg, Color::Rgb(160, 10, 20));
        assert_eq!(buf[(4, 3)].bg, Color::Rgb(180, 30, 40));

        // Skip past end or at u16::MAX does nothing without panicking.
        let mut untouched = Buffer::empty(Rect::new(0, 0, 4, 4));
        grid.render(Rect::new(0, 0, 4, 4), 6, &mut untouched, &theme);
        grid.render(Rect::new(0, 0, 4, 4), u16::MAX, &mut untouched, &theme);
        assert!(untouched.content().iter().all(|c| c.symbol() == " "));
    }

    #[test]
    fn downscales_upscales_and_obeys_html_cell_rule() {
        let theme = truecolor_theme();
        // Large demo image downscaled to timeline thumbnail size, plus a 1x1 upscaled image.
        for (src, size) in [
            (demo_picture(480, 270), (40, 12)),
            (demo_picture(1, 1), (4, 2)),
            (
                DynamicImage::ImageRgb8(demo_picture(60, 40).to_rgb8()),
                (15, 5),
            ),
        ] {
            let grid = HalfblockGrid::encode(&src, size).unwrap();
            let area = Rect::new(0, 0, size.0, size.1);
            let mut buf = Buffer::empty(area);
            grid.render(area, 0, &mut buf, &theme);
            for cell in buf.content() {
                let sym = cell.symbol();
                assert!(
                    sym.graphemes(true).count() <= 1,
                    "more than one grapheme: {sym:?}"
                );
                assert!(!sym.contains('<'), "unexpected '<' in {sym:?}");
                assert!(matches!(sym, "▀" | "▄" | " "), "unexpected symbol {sym:?}");
            }
        }
    }

    #[test]
    fn downgrades_colours_when_no_color_or_256_colour_theme_is_active() {
        let grid = HalfblockGrid::encode(&demo_picture(16, 16), (4, 2)).unwrap();
        let area = Rect::new(0, 0, 4, 2);

        let mut theme_256 = truecolor_theme();
        theme_256.downgrade_to_256();
        let mut buf = Buffer::empty(area);
        grid.render(area, 0, &mut buf, &theme_256);
        assert!(matches!(buf[(0, 0)].fg, Color::Indexed(_)));
        assert!(matches!(buf[(0, 0)].bg, Color::Indexed(_)));

        let mut theme_plain = truecolor_theme();
        theme_plain.strip_colors();
        let mut buf = Buffer::empty(area);
        grid.render(area, 0, &mut buf, &theme_plain);
        assert_eq!(buf[(0, 0)].fg, Color::Reset);
        assert_eq!(buf[(0, 0)].bg, Color::Reset);
    }

    #[test]
    fn large_grid_over_u16_max_cells_does_not_overflow() {
        // 300 × 220 = 66,000 > u16::MAX (65,535).
        let img = demo_picture(300, 440);
        let grid = HalfblockGrid::encode(&img, (300, 220)).unwrap();
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 2));
        // Render the very last two rows (rows 218..220).
        grid.render(Rect::new(0, 0, 10, 2), 218, &mut buf, &truecolor_theme());
        assert_eq!(buf[(0, 1)].symbol(), "▀");
        assert_ne!(buf[(0, 1)].fg, Color::Reset);
    }
}
