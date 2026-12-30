//! The marks on a picture: a triangle on one that can be played, "GIF" on one that moves. A picture that is
//! too small for its mark, or of which that part is scrolled out of sight, has none.

use super::PictureGeometry;
use super::bands::PictureBandRects;
use super::scale::BackingScale;

/// Whether a video's play badge should be painted into the bottom-left corner of the
/// visible picture canvas: true when the bottom row of the picture is visible and the
/// visible rect is at least `6×2` cells.
pub const fn play_mark_visible(skip: u16, width: u16, height: u16, total_rows: u16) -> bool {
    let total = if total_rows < height {
        height
    } else {
        total_rows
    };
    height >= 2 && width >= 6 && skip.saturating_add(height) >= total
}

/// A video picture's play badge on its backing canvas, in canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayBadge {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub radius: f64,
}

/// The smallest play badge worth painting, in canvas pixels (width, height).
const PLAY_BADGE_MIN: (f64, f64) = (14.0, 10.0);

/// Where the play badge goes on the canvas of a picture `geom` drawn as `rects` at `scale`:
/// three cells wide and one high, scaled to the backing canvas, at least [`PLAY_BADGE_MIN`]
/// and at most 60 % of the canvas's width and half its height, in the bottom-left corner of
/// the drawn picture.
///
/// `None` when the canvas cannot hold the smallest badge. The backing canvas is capped at
/// the bitmap's size, so a tiny thumbnail whose event declares a large picture (anyone in a
/// room can send one) gives a canvas of a few pixels in a box of many cells; the bounds of
/// the badge's size would then cross, which must not panic the app.
pub fn play_badge(
    geom: PictureGeometry,
    scale: BackingScale,
    rects: PictureBandRects,
) -> Option<PlayBadge> {
    let canvas_w = f64::from(rects.canvas_w);
    let canvas_h = f64::from(rects.canvas_h);
    let (max_w, max_h) = (canvas_w * 0.6, canvas_h * 0.5);
    if geom.w == 0 || geom.h == 0 || max_w < PLAY_BADGE_MIN.0 || max_h < PLAY_BADGE_MIN.1 {
        return None;
    }
    let cw = f64::from(scale.cell_w()).max(1.0);
    let ch = f64::from(scale.cell_h()).max(1.0);
    let dpr = scale.dpr();
    let sx = canvas_w / (f64::from(geom.w) * cw * dpr);
    let sy = canvas_h / (f64::from(geom.h) * ch * dpr);

    let w = (cw * 3.0 * dpr * sx).clamp(PLAY_BADGE_MIN.0, max_w);
    let h = (ch * dpr * sy).clamp(PLAY_BADGE_MIN.1, max_h);
    let margin_x = (cw * 0.75 * dpr * sx).min(canvas_w - w);
    let margin_y = (ch * 0.25 * dpr * sy).min(canvas_h - h);
    Some(PlayBadge {
        x: (rects.dx + margin_x).clamp(0.0, canvas_w - w),
        y: (canvas_h - h - margin_y).max(0.0),
        w,
        h,
        radius: (h * 0.3).min(w * 0.25),
    })
}

/// Whether a `" GIF "` badge should be painted into the bottom-right corner of the
/// visible picture canvas: true when the bottom row is visible and the box is at least
/// `7×2` cells (enough room beside the corner margin without crowding small stickers).
pub const fn gif_badge_visible(skip: u16, width: u16, height: u16, total_rows: u16) -> bool {
    let total = if total_rows < height {
        height
    } else {
        total_rows
    };
    height >= 2 && width >= 7 && skip.saturating_add(height) >= total
}

/// A picture's `" GIF "` badge on its backing canvas, in canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GifBadge {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub radius: f64,
    pub font_px: f64,
}

/// Minimum `" GIF "` badge size in canvas pixels.
const GIF_BADGE_MIN: (f64, f64) = (24.0, 10.0);

/// Bottom-right `" GIF "` badge geometry matching [`play_badge`]'s safety bounds so a
/// tiny thumbnail whose event declares a large box never panics.
pub fn gif_badge_rect(
    geom: PictureGeometry,
    scale: BackingScale,
    rects: PictureBandRects,
) -> Option<GifBadge> {
    let canvas_w = f64::from(rects.canvas_w);
    let canvas_h = f64::from(rects.canvas_h);
    let (max_w, max_h) = (canvas_w * 0.65, canvas_h * 0.5);
    if geom.w == 0 || geom.h == 0 || max_w < GIF_BADGE_MIN.0 || max_h < GIF_BADGE_MIN.1 {
        return None;
    }
    let cw = f64::from(scale.cell_w()).max(1.0);
    let ch = f64::from(scale.cell_h()).max(1.0);
    let dpr = scale.dpr();
    let sx = canvas_w / (f64::from(geom.w) * cw * dpr);
    let sy = canvas_h / (f64::from(geom.h) * ch * dpr);

    let w = (cw * 4.5 * dpr * sx).clamp(GIF_BADGE_MIN.0, max_w);
    let h = (ch * dpr * sy).clamp(GIF_BADGE_MIN.1, max_h);
    let margin_x = (cw * 0.6 * dpr * sx).min(canvas_w - w);
    let margin_y = (ch * 0.25 * dpr * sy).min(canvas_h - h);
    let right_edge = (rects.dx + rects.dw).min(canvas_w);
    Some(GifBadge {
        x: (right_edge - w - margin_x).clamp(0.0, canvas_w - w),
        y: (canvas_h - h - margin_y).max(0.0),
        w,
        h,
        radius: (h * 0.3).min(w * 0.25),
        font_px: (h * 0.62).clamp(7.0, 24.0),
    })
}

#[cfg(test)]
mod tests;
