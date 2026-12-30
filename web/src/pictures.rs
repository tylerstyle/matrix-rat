//! Pure keyed-reconciliation and aspect-preserving band geometry for the browser's
//! message and viewer `<canvas>` picture layer (built and unit-tested natively in
//! `cargo test --workspace`; DOM wiring lives in `pictures_dom`).

use std::collections::{HashMap, HashSet};

use matrix_rat_engine::engine::{App, PictureKind, PicturePlacement};

use crate::slots;

/// Quantized cell-metric and DPR snapshot used to skip steady-frame DOM work when
/// neither placements nor backing pixel density changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackingScale {
    cell_w_bits: u32,
    cell_h_bits: u32,
    dpr_bits: u64,
}

impl BackingScale {
    pub fn new(cell_w: f32, cell_h: f32, dpr: f64) -> Self {
        let cw = if cell_w.is_finite() && cell_w > 0.0 {
            cell_w
        } else {
            0.0
        };
        let ch = if cell_h.is_finite() && cell_h > 0.0 {
            cell_h
        } else {
            0.0
        };
        let dpr = if dpr.is_finite() && dpr > 0.0 {
            dpr
        } else {
            1.0
        };
        Self {
            cell_w_bits: cw.to_bits(),
            cell_h_bits: ch.to_bits(),
            dpr_bits: dpr.to_bits(),
        }
    }

    pub fn cell_w(self) -> f32 {
        f32::from_bits(self.cell_w_bits)
    }

    pub fn cell_h(self) -> f32 {
        f32::from_bits(self.cell_h_bits)
    }

    pub fn dpr(self) -> f64 {
        f64::from_bits(self.dpr_bits)
    }
}

/// Pure state for `listen::DprWatch`: tracks which `devicePixelRatio` the active one-shot
/// `matchMedia("(resolution: <dpr>dppx)")` listener is armed for and whether its `change`
/// event has already consumed it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DprWatchState {
    armed_dpr_bits: Option<u64>,
    consumed: bool,
}

impl DprWatchState {
    /// Marks the active one-shot listener as consumed when its `change` event fires.
    pub fn on_fired(&mut self) {
        self.consumed = true;
    }

    /// Clears the watched state (on shell stop or before removing the listener).
    pub fn clear(&mut self) {
        self.armed_dpr_bits = None;
        self.consumed = false;
    }

    /// Returns `true` if a fresh `matchMedia` listener must be armed for `dpr`: whenever
    /// none is armed, `dpr` changed, or the previous one-shot listener was consumed (even
    /// if DPR moved `A -> B -> A` before the handler ran).
    pub fn needs_arm(&self, dpr: f64) -> bool {
        let dpr = BackingScale::new(1.0, 1.0, dpr).dpr();
        self.consumed || self.armed_dpr_bits != Some(dpr.to_bits())
    }

    /// Records that a fresh one-shot listener is now armed for `dpr`.
    pub fn mark_armed(&mut self, dpr: f64) {
        let dpr = BackingScale::new(1.0, 1.0, dpr).dpr();
        self.armed_dpr_bits = Some(dpr.to_bits());
        self.consumed = false;
    }
}

/// Stable key for reusing a `<canvas class="mr-picture">` or animated
/// `<div class="mr-picture mr-picture-anim"><img>` across frames (such as scrolling a room
/// timeline). For still `<canvas>` slots, moving across grid cells updates only CSS custom
/// properties while changing the visible clip slice recreates the band. For playing
/// animated slots, the clip slice and still bitmap ID are normalized out of the key so
/// scrolling past an edge or evicting/reloading the still bitmap keeps the playing `<img>`
/// mounted and updates only CSS custom properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PictureCanvasKey {
    pub id: u64,
    pub anim_id: Option<u64>,
    pub skip: u16,
    pub area_rows: u16,
    pub total_rows: u16,
    pub play_mark: bool,
    pub gif_badge: bool,
    pub playing: bool,
    pub is_viewer: bool,
    pub occurrence: u16,
}

/// Animation eligibility context supplied by the browser shell on each frame.
#[derive(Clone, Copy)]
pub struct AnimContext<'a> {
    pub allowed: bool,
    pub rev: u64,
    pub has_anim: &'a dyn Fn(u64) -> bool,
}

/// Grid-cell geometry and vertical clip slice of one placed picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureGeometry {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub skip: u16,
    pub total_rows: u16,
}

impl PictureGeometry {
    pub const fn from_placement(p: PicturePlacement) -> Self {
        let total_rows = if p.total_rows < p.height {
            p.height
        } else {
            p.total_rows
        };
        Self {
            x: p.x,
            y: p.y,
            w: p.width,
            h: p.height,
            skip: p.skip,
            total_rows,
        }
    }
}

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

/// Maps a frame's picture placements to unique [`PictureCanvasKey`]s, [`PictureGeometry`]s,
/// and the underlying still `bitmap_id` (kept separate because playing slots normalize `id`
/// out of [`PictureCanvasKey`]).
pub fn keyed_slots(
    placements: &[PicturePlacement],
    animate_allowed: bool,
    viewer_zoomed: bool,
    has_anim: &dyn Fn(u64) -> bool,
) -> Vec<(PictureCanvasKey, PictureGeometry, u64)> {
    #[derive(Hash, PartialEq, Eq)]
    struct Base {
        id: u64,
        anim_id: Option<u64>,
        skip: u16,
        area_rows: u16,
        total_rows: u16,
        play_mark: bool,
        gif_badge: bool,
        playing: bool,
        is_viewer: bool,
    }
    let mut seen: HashMap<Base, u16> = HashMap::with_capacity(placements.len());
    let mut out = Vec::with_capacity(placements.len());
    for &p in placements {
        let (play_mark, is_viewer) = match p.kind {
            PictureKind::Inline { play_mark } => (play_mark, false),
            PictureKind::Viewer => (false, true),
        };
        let playing = animate_allowed
            && p.plays
            && (!is_viewer || !viewer_zoomed)
            && p.anim_id.is_some_and(has_anim);
        let gif_badge = !playing && p.gif_badge;
        let total_rows = p.total_rows.max(p.height);
        let (key_id, key_anim_id, key_skip, key_area_rows, key_total_rows) = if playing {
            (0, p.anim_id, 0, 0, 0)
        } else {
            (p.id, None, p.skip, p.height, total_rows)
        };
        let base = Base {
            id: key_id,
            anim_id: key_anim_id,
            skip: key_skip,
            area_rows: key_area_rows,
            total_rows: key_total_rows,
            play_mark,
            gif_badge,
            playing,
            is_viewer,
        };
        let count = seen.entry(base).or_insert(0);
        let occurrence = *count;
        *count = count.saturating_add(1);
        out.push((
            PictureCanvasKey {
                id: key_id,
                anim_id: key_anim_id,
                skip: key_skip,
                area_rows: key_area_rows,
                total_rows: key_total_rows,
                play_mark,
                gif_badge,
                playing,
                is_viewer,
                occurrence,
            },
            PictureGeometry::from_placement(p),
            p.id,
        ));
    }
    out
}

/// Minimal view of [`App`] needed by [`PictureSlots`] (implemented by [`App`] in
/// production and by a lightweight mock in native unit tests).
pub trait PictureHost {
    fn picture_placements(&self) -> &[PicturePlacement];
    fn bitmap_size(&self, id: u64) -> Option<(u32, u32)>;
    fn report_picture_canvas_failed(&mut self, id: u64);
    fn report_picture_canvas_ok(&mut self, id: u64);
}

impl PictureHost for App {
    fn picture_placements(&self) -> &[PicturePlacement] {
        App::picture_placements(self)
    }

    fn bitmap_size(&self, id: u64) -> Option<(u32, u32)> {
        App::picture_bitmap_size(self, id)
    }

    fn report_picture_canvas_failed(&mut self, id: u64) {
        App::report_picture_canvas_failed(self, id);
    }

    fn report_picture_canvas_ok(&mut self, id: u64) {
        App::report_picture_canvas_ok(self, id);
    }
}

/// Operations on concrete picture slots (DOM `<canvas>` elements on wasm; fake slots in
/// native unit tests).
pub trait PictureSlotOps<S> {
    fn geometry(slot: &S) -> PictureGeometry;
    fn backing(slot: &S) -> (u32, u32);
    fn still_id(slot: &S) -> u64;
    fn apply_geometry(&mut self, slot: &mut S, geom: PictureGeometry);
    fn create<H: PictureHost>(
        &mut self,
        host: &H,
        key: PictureCanvasKey,
        still_id: u64,
        geom: PictureGeometry,
        scale: BackingScale,
        viewer_transform: ViewerTransform,
    ) -> Option<S>;
    fn repaint<H: PictureHost>(
        &mut self,
        slot: &mut S,
        host: &H,
        key: PictureCanvasKey,
        geom: PictureGeometry,
        scale: BackingScale,
        viewer_transform: ViewerTransform,
    ) -> bool;
    fn release_backing_ids(&mut self, _slot: &mut S, _ids: &[u64]) {}
    fn set_pinned_anims(&mut self, _anim_ids: &[u64]) {}
    fn destroy(&mut self, slot: S);
}

#[derive(Debug, Clone, Copy)]
pub struct RepaintContext {
    pub scale: BackingScale,
    pub theme_changed: bool,
    pub viewer_transform: ViewerTransform,
    pub transform_changed: bool,
}

/// Whether a slot's current backing dimensions differ from the desired backing dimensions
/// for `(key, geom, ctx)` or its play-mark visibility changed on a width change.
pub fn needs_repaint<H: PictureHost>(
    host: &H,
    key: PictureCanvasKey,
    prev_geom: PictureGeometry,
    geom: PictureGeometry,
    current: (u32, u32),
    ctx: RepaintContext,
) -> bool {
    if key.playing {
        return false;
    }
    if key.is_viewer && ctx.transform_changed {
        return true;
    }
    let has_play_mark =
        key.play_mark && play_mark_visible(key.skip, geom.w, geom.h, key.total_rows);
    let had_play_mark =
        key.play_mark && play_mark_visible(key.skip, prev_geom.w, prev_geom.h, key.total_rows);
    let has_gif_badge =
        key.gif_badge && gif_badge_visible(key.skip, geom.w, geom.h, key.total_rows);
    let had_gif_badge =
        key.gif_badge && gif_badge_visible(key.skip, prev_geom.w, prev_geom.h, key.total_rows);
    if has_play_mark != had_play_mark
        || has_gif_badge != had_gif_badge
        || (ctx.theme_changed && (has_play_mark || has_gif_badge))
    {
        return true;
    }
    let Some((src_w, src_h)) = host.bitmap_size(key.id) else {
        return false;
    };
    let rects = if key.is_viewer {
        viewer_zoomed_rects(
            src_w,
            src_h,
            geom.w,
            geom.h,
            ctx.scale,
            ctx.viewer_transform,
        )
    } else {
        picture_band_rects(
            src_w,
            src_h,
            geom.w,
            geom.h,
            key.skip,
            key.total_rows,
            ctx.scale,
        )
    };
    rects.is_some_and(|rects| (rects.canvas_w, rects.canvas_h) != current)
}

/// Pure DOM-free slot bookkeeping shared between the browser's `PictureLayer` and native
/// unit tests: tracks active slots, reconciles placement diffs, destroys every slot of a
/// failed `id` before updating `last_placements`, and notifies [`PictureHost`] of failed
/// and succeeded picture ids.
pub struct PictureSlots<S> {
    last_placements: Vec<PicturePlacement>,
    last_scale: Option<BackingScale>,
    last_theme_rev: Option<u64>,
    last_viewer_transform: ViewerTransform,
    last_animate_allowed: bool,
    last_anim_rev: u64,
    last_viewer_zoomed: bool,
    force_reconcile: bool,
    last_pinned: Vec<u64>,
    slots: HashMap<PictureCanvasKey, S>,
}

impl<S> Default for PictureSlots<S> {
    fn default() -> Self {
        Self {
            last_placements: Vec::new(),
            last_scale: None,
            last_theme_rev: None,
            last_viewer_transform: ViewerTransform::default(),
            last_animate_allowed: false,
            last_anim_rev: 0,
            last_viewer_zoomed: false,
            force_reconcile: false,
            last_pinned: Vec::new(),
            slots: HashMap::new(),
        }
    }
}

impl<S> PictureSlots<S> {
    pub fn clear<O: PictureSlotOps<S>>(&mut self, ops: &mut O) {
        for (_, slot) in self.slots.drain() {
            ops.destroy(slot);
        }
        self.last_placements.clear();
        self.last_scale = None;
        self.last_theme_rev = None;
        self.last_viewer_transform = ViewerTransform::default();
        self.last_animate_allowed = false;
        self.last_anim_rev = 0;
        self.last_viewer_zoomed = false;
        self.force_reconcile = false;
        self.last_pinned.clear();
    }

    fn update_pinned_anims<O: PictureSlotOps<S>>(
        &mut self,
        has_anim: &dyn Fn(u64) -> bool,
        ops: &mut O,
    ) {
        // Pin every anim_id placed in this frame that has a blob, even when
        // `animate_allowed == false` (M3: paused windows/dimmed popups must not evict
        // visible GIFs in an endless refetch loop).
        let mut next: Vec<u64> = self
            .last_placements
            .iter()
            .filter_map(|p| p.anim_id.filter(|&aid| has_anim(aid)))
            .collect();
        next.sort_unstable();
        next.dedup();
        if next != self.last_pinned {
            self.last_pinned = next;
            ops.set_pinned_anims(&self.last_pinned);
        }
    }

    /// Immediately destroys still `<canvas>` slots whose bitmap `id` is being released
    /// (e.g. fast room leave) and clears matching backing canvases inside still-loading
    /// animated slots, without tearing down playing `<img>` overlays backed by stable
    /// `anim_id`s.
    pub fn release_ids<O: PictureSlotOps<S>>(&mut self, ids: &[u64], ops: &mut O) {
        if ids.is_empty() {
            return;
        }
        let doomed: Vec<PictureCanvasKey> = self
            .slots
            .keys()
            .copied()
            .filter(|k| !k.playing && ids.contains(&k.id))
            .collect();
        for key in doomed {
            if let Some(slot) = self.slots.remove(&key) {
                ops.destroy(slot);
            }
        }
        for (key, slot) in &mut self.slots {
            if key.playing {
                ops.release_backing_ids(slot, ids);
            }
        }
        self.last_placements.retain(|p| !ids.contains(&p.id));
        if !self.slots.is_empty() {
            // A retained playing slot may have been dropped from `last_placements` when
            // its still bitmap was released (e.g. room switch); force the next sync to
            // reconcile even if `placements` is empty.
            self.force_reconcile = true;
        }
    }

    /// Destroys only animated `<img>` slots whose `anim_id` is in `anim_ids` (e.g. after
    /// `AnimBlobCache` LRU eviction or `error`), forcing the next sync to fall back to
    /// the still `<canvas>`.
    pub fn release_anim_ids<O: PictureSlotOps<S>>(&mut self, anim_ids: &[u64], ops: &mut O) {
        if anim_ids.is_empty() {
            return;
        }
        let doomed: Vec<PictureCanvasKey> = self
            .slots
            .keys()
            .copied()
            .filter(|k| k.playing && k.anim_id.is_some_and(|aid| anim_ids.contains(&aid)))
            .collect();
        for key in doomed {
            if let Some(slot) = self.slots.remove(&key) {
                ops.destroy(slot);
            }
        }
        let before = self.last_pinned.len();
        self.last_pinned.retain(|aid| !anim_ids.contains(aid));
        if self.last_pinned.len() != before {
            ops.set_pinned_anims(&self.last_pinned);
        }
        self.last_placements.clear();
        self.force_reconcile = true;
    }

    /// Destroys all currently mounted animated `<img>` slots immediately (e.g. on
    /// `pagehide`), revoking every active `blob:` URL without dropping still canvases or
    /// clearing pinned IDs (M3: paused visible placements remain pinned).
    pub fn release_all_anims<O: PictureSlotOps<S>>(&mut self, ops: &mut O) {
        let doomed: Vec<PictureCanvasKey> =
            self.slots.keys().copied().filter(|k| k.playing).collect();
        if doomed.is_empty() {
            return;
        }
        for key in doomed {
            if let Some(slot) = self.slots.remove(&key) {
                ops.destroy(slot);
            }
        }
        self.last_animate_allowed = false;
        self.last_placements.clear();
        self.force_reconcile = true;
    }

    /// Whether `dpr` differs from the backing scale last synced while at least one picture
    /// slot is active.
    pub fn dpr_changed(&self, dpr: f64) -> bool {
        let dpr = BackingScale::new(1.0, 1.0, dpr).dpr();
        !self.slots.is_empty()
            && self
                .last_scale
                .is_some_and(|scale| scale.dpr().to_bits() != dpr.to_bits())
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    fn contains_id(&self, id: u64) -> bool {
        self.slots.keys().any(|k| k.id == id)
    }

    fn destroy_slots_for_ids<O: PictureSlotOps<S>>(&mut self, ids: &[u64], ops: &mut O) {
        if ids.is_empty() {
            return;
        }
        let doomed: Vec<PictureCanvasKey> = self
            .slots
            .iter()
            .filter(|(k, slot)| ids.contains(&k.id) || ids.contains(&O::still_id(slot)))
            .map(|(&k, _)| k)
            .collect();
        for key in doomed {
            if let Some(slot) = self.slots.remove(&key) {
                ops.destroy(slot);
            }
        }
    }

    /// Reconciles `host.picture_placements()` into `self.slots` and reports any failed or
    /// succeeded picture ids back to `host`.
    #[expect(clippy::too_many_arguments, reason = "per-frame browser sync snapshot")]
    pub fn sync_with_host<H: PictureHost, O: PictureSlotOps<S>>(
        &mut self,
        host: &mut H,
        cell_size: (f32, f32),
        dpr: f64,
        theme_rev: u64,
        viewer_transform: ViewerTransform,
        anim: AnimContext<'_>,
        ops: &mut O,
    ) -> Vec<u64> {
        let (changed, failed) =
            self.sync(host, cell_size, dpr, theme_rev, viewer_transform, anim, ops);
        if changed {
            for &id in &failed {
                host.report_picture_canvas_failed(id);
            }
            for placement in &self.last_placements {
                host.report_picture_canvas_ok(placement.id);
            }
        }
        failed
    }

    #[expect(clippy::too_many_arguments, reason = "per-frame browser sync snapshot")]
    fn sync<H: PictureHost, O: PictureSlotOps<S>>(
        &mut self,
        host: &H,
        cell_size: (f32, f32),
        dpr: f64,
        theme_rev: u64,
        viewer_transform: ViewerTransform,
        anim: AnimContext<'_>,
        ops: &mut O,
    ) -> (bool, Vec<u64>) {
        let placements = host.picture_placements();
        let scale = BackingScale::new(cell_size.0, cell_size.1, dpr);
        let scale_changed = self.last_scale != Some(scale);
        let theme_changed = self.last_theme_rev != Some(theme_rev);
        let transform_changed = self.last_viewer_transform != viewer_transform;
        let viewer_zoomed = !viewer_transform.is_identity();
        let anim_mode_changed = self.last_animate_allowed != anim.allowed
            || self.last_anim_rev != anim.rev
            || self.last_viewer_zoomed != viewer_zoomed;
        let has_viewer = self.slots.keys().any(|k| k.is_viewer);
        let placements_same = !self.force_reconcile && self.last_placements == placements;
        if placements_same
            && !scale_changed
            && !anim_mode_changed
            && (!theme_changed || self.slots.is_empty())
            && (!transform_changed || !has_viewer)
        {
            self.last_theme_rev = Some(theme_rev);
            self.last_viewer_transform = viewer_transform;
            return (false, Vec::new());
        }

        let mut failed: Vec<u64> = Vec::new();
        let record_failed = |failed: &mut Vec<u64>, id: u64| {
            if !failed.contains(&id) {
                failed.push(id);
            }
        };

        if placements_same && !anim_mode_changed {
            let keys: Vec<PictureCanvasKey> = self.slots.keys().copied().collect();
            for key in keys {
                if failed.contains(&key.id) {
                    continue;
                }
                let (geom, backing) = {
                    let Some(slot) = self.slots.get(&key) else {
                        continue;
                    };
                    (O::geometry(slot), O::backing(slot))
                };
                let repaint_ctx = RepaintContext {
                    scale,
                    theme_changed,
                    viewer_transform,
                    transform_changed,
                };
                if !needs_repaint(host, key, geom, geom, backing, repaint_ctx) {
                    continue;
                }
                let repainted = self.slots.get_mut(&key).is_some_and(|slot| {
                    ops.repaint(slot, host, key, geom, scale, viewer_transform)
                });
                if !repainted {
                    record_failed(&mut failed, key.id);
                }
            }
            self.destroy_slots_for_ids(&failed, ops);
            self.last_scale = Some(scale);
            self.last_theme_rev = Some(theme_rev);
            self.last_viewer_transform = viewer_transform;
            self.last_animate_allowed = anim.allowed;
            self.last_anim_rev = anim.rev;
            self.last_viewer_zoomed = viewer_zoomed;
            if !failed.is_empty() {
                self.last_placements = slots::placed_without_failed(placements, &failed, |p| p.id);
            }
            return (true, failed);
        }

        let active: HashSet<PictureCanvasKey> = self.slots.keys().copied().collect();
        let next_slots = keyed_slots(placements, anim.allowed, viewer_zoomed, anim.has_anim);
        let diff = slots::diff(&active, next_slots, |slot| slot.0);

        for key in diff.remove {
            if let Some(slot) = self.slots.remove(&key) {
                ops.destroy(slot);
            }
        }
        for (key, geom, still_id) in diff.update {
            if failed.contains(&still_id) {
                continue;
            }
            let prev = self.slots.get(&key).map(O::geometry);
            let needs_check = prev.is_some_and(|prev| {
                scale_changed
                    || prev.w != geom.w
                    || prev.h != geom.h
                    || theme_changed
                    || (key.is_viewer && transform_changed)
            });
            if let Some(slot) = self.slots.get_mut(&key) {
                ops.apply_geometry(slot, geom);
            }
            let repaint_ctx = RepaintContext {
                scale,
                theme_changed,
                viewer_transform,
                transform_changed,
            };
            if needs_check
                && let Some(prev_geom) = prev
                && let Some(backing) = self.slots.get(&key).map(O::backing)
                && needs_repaint(host, key, prev_geom, geom, backing, repaint_ctx)
            {
                let repainted = self.slots.get_mut(&key).is_some_and(|slot| {
                    ops.repaint(slot, host, key, geom, scale, viewer_transform)
                });
                if !repainted {
                    record_failed(&mut failed, still_id);
                }
            }
        }
        for (key, geom, still_id) in diff.create {
            if failed.contains(&still_id) {
                continue;
            }
            if let Some(slot) = ops.create(host, key, still_id, geom, scale, viewer_transform) {
                self.slots.insert(key, slot);
            } else {
                record_failed(&mut failed, still_id);
            }
        }

        self.destroy_slots_for_ids(&failed, ops);
        self.last_scale = Some(scale);
        self.last_theme_rev = Some(theme_rev);
        self.last_viewer_transform = viewer_transform;
        self.last_animate_allowed = anim.allowed;
        self.last_anim_rev = anim.rev;
        self.last_viewer_zoomed = viewer_zoomed;
        self.last_placements = slots::placed_without_failed(placements, &failed, |p| p.id);
        self.force_reconcile = false;
        self.update_pinned_anims(anim.has_anim, ops);
        (true, failed)
    }
}

#[cfg(test)]
mod tests;
