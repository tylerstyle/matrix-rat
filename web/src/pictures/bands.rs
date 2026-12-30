//! Which part of a picture is painted, and where. Of one that is partly scrolled out of sight only a band is
//! seen, and it keeps its shape; the one in the viewer is made larger and moved by the user.

use super::scale::BackingScale;

/// Computed backing store size plus source (`ImageBitmap`) and destination (`<canvas>`)
/// rectangles for drawing a whole or vertically clipped picture band with zero cropping
/// and exact aspect ratio preservation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PictureBandRects {
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub sx: f64,
    pub sy: f64,
    pub sw: f64,
    pub sh: f64,
    pub dx: f64,
    pub dy: f64,
    pub dw: f64,
    pub dh: f64,
    pub non_empty: bool,
}

/// Computes the canvas backing dimensions and exact source/destination drawImage rectangles
/// for a picture of `src_w × src_h` pixels placed in `w × total_rows` grid cells, showing
/// only the visible band `[skip .. skip + h)` at `scale`.
///
/// Unlike avatars (CSS `object-fit: cover`), pictures are NEVER cropped to fill: the full unclipped
/// image is `contain`-fitted proportionally inside `(w * cell_w * dpr, total_rows * cell_h * dpr)`,
/// centered within the full box, and intersected with the visible row band `[skip, skip + h)`.
/// Canvas backing dimensions `(canvas_w, canvas_h)` keep the visible CSS box's aspect ratio
/// and are capped so backing pixels never exceed `(src_w, src_h)`.
pub fn picture_band_rects(
    src_w: u32,
    src_h: u32,
    w: u16,
    h: u16,
    skip: u16,
    total_rows: u16,
    scale: BackingScale,
) -> Option<PictureBandRects> {
    if src_w == 0 || src_h == 0 || w == 0 || h == 0 {
        return None;
    }
    let total = total_rows.max(skip.saturating_add(h)).max(1);
    let cw = f64::from(scale.cell_w());
    let ch = f64::from(scale.cell_h());
    let (cw, ch, dpr) = if cw > 0.0 && ch > 0.0 {
        (cw, ch, scale.dpr())
    } else {
        (10.0, 20.0, 1.0)
    };

    let full_box_w = (f64::from(w) * cw * dpr).max(1.0);
    let full_box_h = (f64::from(total) * ch * dpr).max(1.0);
    let vis_box_w = full_box_w;
    let vis_box_h = (f64::from(h) * ch * dpr).max(1.0);

    // Cap backing store dimensions uniformly so backing pixels stay <= source bitmap pixels
    // while preserving the exact aspect ratio of the visible CSS cell box.
    let cap = (f64::from(src_w) / vis_box_w)
        .min(f64::from(src_h) / vis_box_h)
        .min(1.0);
    let canvas_w = (vis_box_w * cap).round().max(1.0).min(f64::from(src_w)) as u32;
    let canvas_h = (vis_box_h * cap).round().max(1.0).min(f64::from(src_h)) as u32;

    let bw_f = f64::from(src_w);
    let bh_f = f64::from(src_h);
    let fit_scale = (full_box_w / bw_f).min(full_box_h / bh_f);
    let fit_w = bw_f * fit_scale;
    let fit_h = bh_f * fit_scale;
    let fit_x0 = (full_box_w - fit_w) * 0.5;
    let fit_x1 = fit_x0 + fit_w;
    let fit_y0 = (full_box_h - fit_h) * 0.5;
    let fit_y1 = fit_y0 + fit_h;

    let band_y0 = f64::from(skip) * ch * dpr;
    let band_y1 = f64::from(skip.saturating_add(h)) * ch * dpr;
    let vis_y0 = band_y0.max(fit_y0);
    let vis_y1 = band_y1.min(fit_y1);

    if vis_y1 <= vis_y0 + 1e-9 || fit_x1 <= fit_x0 + 1e-9 {
        return Some(PictureBandRects {
            canvas_w,
            canvas_h,
            sx: 0.0,
            sy: 0.0,
            sw: 0.0,
            sh: 0.0,
            dx: 0.0,
            dy: 0.0,
            dw: 0.0,
            dh: 0.0,
            non_empty: false,
        });
    }

    let sy = ((vis_y0 - fit_y0) / fit_scale).clamp(0.0, bh_f);
    let sh = ((vis_y1 - vis_y0) / fit_scale).clamp(0.0, bh_f - sy);
    let scale_x = f64::from(canvas_w) / vis_box_w;
    let scale_y = f64::from(canvas_h) / vis_box_h;
    let dx = fit_x0 * scale_x;
    let dy = (vis_y0 - band_y0) * scale_y;
    let dw = (fit_x1 - fit_x0) * scale_x;
    let dh = (vis_y1 - vis_y0) * scale_y;

    Some(PictureBandRects {
        canvas_w,
        canvas_h,
        sx: 0.0,
        sy,
        sw: bw_f,
        sh,
        dx,
        dy,
        dw,
        dh,
        non_empty: sh > 0.0 && dw > 0.0 && dh > 0.0,
    })
}

/// Zoom & pan transform for the full-screen picture viewer (`1.0..=5.0`, CSS px pan).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewerTransform {
    pub scale: f64,
    pub pan_x_css: f64,
    pub pan_y_css: f64,
}

impl Default for ViewerTransform {
    fn default() -> Self {
        Self {
            scale: 1.0,
            pan_x_css: 0.0,
            pan_y_css: 0.0,
        }
    }
}

impl ViewerTransform {
    pub fn is_identity(&self) -> bool {
        (!self.scale.is_finite() || self.scale <= 1.01)
            && (!self.pan_x_css.is_finite() || self.pan_x_css.abs() < 1e-6)
            && (!self.pan_y_css.is_finite() || self.pan_y_css.abs() < 1e-6)
    }
}

/// Maximum backing pixel dimension for a zoomed viewer `<canvas>`.
const VIEWER_MAX_BACKING: f64 = 2048.0;

/// Computes backing store dimensions and source/destination `drawImage` rectangles for the
/// picture viewer at `transform` (`scale` in `1.0..=5.0`, `(pan_x_css, pan_y_css)` pan).
///
/// When `transform.is_identity()`, delegates directly to [`picture_band_rects`]. When
/// zoomed in, computes the zoomed & panned image rect inside the viewer's device-pixel box
/// and maps the visible clipped region back to source `(sx, sy, sw, sh)` and destination
/// `(dx, dy, dw, dh)` so the picture zooms inside its canvas without ever scaling the page.
pub fn viewer_zoomed_rects(
    src_w: u32,
    src_h: u32,
    w: u16,
    h: u16,
    scale: BackingScale,
    transform: ViewerTransform,
) -> Option<PictureBandRects> {
    if transform.is_identity() {
        return picture_band_rects(src_w, src_h, w, h, 0, h, scale);
    }
    if src_w == 0 || src_h == 0 || w == 0 || h == 0 {
        return None;
    }
    let s = transform.scale.clamp(1.0, 5.0);
    let cw = f64::from(scale.cell_w());
    let ch = f64::from(scale.cell_h());
    let (cw, ch, dpr) = if cw > 0.0 && ch > 0.0 {
        (cw, ch, scale.dpr())
    } else {
        (10.0, 20.0, 1.0)
    };

    let vis_box_w = (f64::from(w) * cw * dpr).max(1.0);
    let vis_box_h = (f64::from(h) * ch * dpr).max(1.0);

    // Keep full device-pixel backing capped at VIEWER_MAX_BACKING (invariant to zoom
    // scale so wide/tall images stay crisp on portrait/landscape viewports and pinching
    // never reallocates the canvas backing store every frame).
    let cap = (VIEWER_MAX_BACKING / vis_box_w)
        .min(VIEWER_MAX_BACKING / vis_box_h)
        .min(1.0);
    let canvas_w = (vis_box_w * cap).round().clamp(1.0, VIEWER_MAX_BACKING) as u32;
    let canvas_h = (vis_box_h * cap).round().clamp(1.0, VIEWER_MAX_BACKING) as u32;

    let bw_f = f64::from(src_w);
    let bh_f = f64::from(src_h);
    let fit_scale = (vis_box_w / bw_f).min(vis_box_h / bh_f);
    let zoom_scale = fit_scale * s;
    let zoom_w = bw_f * zoom_scale;
    let zoom_h = bh_f * zoom_scale;

    let pan_x = if transform.pan_x_css.is_finite() {
        transform.pan_x_css * dpr
    } else {
        0.0
    };
    let pan_y = if transform.pan_y_css.is_finite() {
        transform.pan_y_css * dpr
    } else {
        0.0
    };
    let cx = vis_box_w * 0.5 + pan_x;
    let cy = vis_box_h * 0.5 + pan_y;
    let zx0 = cx - zoom_w * 0.5;
    let zx1 = cx + zoom_w * 0.5;
    let zy0 = cy - zoom_h * 0.5;
    let zy1 = cy + zoom_h * 0.5;

    let vx0 = zx0.max(0.0);
    let vx1 = zx1.min(vis_box_w);
    let vy0 = zy0.max(0.0);
    let vy1 = zy1.min(vis_box_h);

    if vx1 <= vx0 + 1e-9 || vy1 <= vy0 + 1e-9 {
        return Some(PictureBandRects {
            canvas_w,
            canvas_h,
            sx: 0.0,
            sy: 0.0,
            sw: 0.0,
            sh: 0.0,
            dx: 0.0,
            dy: 0.0,
            dw: 0.0,
            dh: 0.0,
            non_empty: false,
        });
    }

    let sx = ((vx0 - zx0) / zoom_scale).clamp(0.0, bw_f);
    let sy = ((vy0 - zy0) / zoom_scale).clamp(0.0, bh_f);
    let sw = ((vx1 - vx0) / zoom_scale).clamp(0.0, bw_f - sx);
    let sh = ((vy1 - vy0) / zoom_scale).clamp(0.0, bh_f - sy);

    let scale_x = f64::from(canvas_w) / vis_box_w;
    let scale_y = f64::from(canvas_h) / vis_box_h;
    let dx = (vx0 * scale_x).clamp(0.0, f64::from(canvas_w));
    let dy = (vy0 * scale_y).clamp(0.0, f64::from(canvas_h));
    let dw = ((vx1 - vx0) * scale_x).clamp(0.0, f64::from(canvas_w) - dx);
    let dh = ((vy1 - vy0) * scale_y).clamp(0.0, f64::from(canvas_h) - dy);

    Some(PictureBandRects {
        canvas_w,
        canvas_h,
        sx,
        sy,
        sw,
        sh,
        dx,
        dy,
        dw,
        dh,
        non_empty: sw > 0.0 && sh > 0.0 && dw > 0.0 && dh > 0.0,
    })
}

#[cfg(test)]
mod tests;
