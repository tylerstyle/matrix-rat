//! Pure keyed-reconciliation and aspect-preserving band geometry for the browser's
//! message and viewer `<canvas>` picture layer (built and unit-tested natively in
//! `cargo test --workspace`; DOM wiring lives in `pictures_dom`).

use std::collections::{HashMap, HashSet};

use matrix_rat_engine::engine::{App, PictureKind, PicturePlacement};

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

/// Filters `placements` to those whose ids did not fail canvas creation.
pub fn placed_without_failed(
    placements: &[PicturePlacement],
    failed_ids: &[u64],
) -> Vec<PicturePlacement> {
    if failed_ids.is_empty() {
        placements.to_vec()
    } else {
        placements
            .iter()
            .copied()
            .filter(|p| !failed_ids.contains(&p.id))
            .collect()
    }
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

/// Result of reconciling the previous frame's active picture keys against the current frame's
/// placements.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PictureDiff {
    pub remove: Vec<PictureCanvasKey>,
    pub create: Vec<(PictureCanvasKey, PictureGeometry, u64)>,
    pub update: Vec<(PictureCanvasKey, PictureGeometry, u64)>,
}

/// Computes minimal DOM changes between `active_keys` and `next_slots`.
pub fn diff_slots(
    active_keys: &HashSet<PictureCanvasKey>,
    next_slots: Vec<(PictureCanvasKey, PictureGeometry, u64)>,
) -> PictureDiff {
    let mut keep = HashSet::with_capacity(next_slots.len());
    let mut diff = PictureDiff::default();
    for (key, geom, still_id) in next_slots {
        keep.insert(key);
        if active_keys.contains(&key) {
            diff.update.push((key, geom, still_id));
        } else {
            diff.create.push((key, geom, still_id));
        }
    }
    for &key in active_keys {
        if !keep.contains(&key) {
            diff.remove.push(key);
        }
    }
    diff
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
                self.last_placements = placed_without_failed(placements, &failed);
            }
            return (true, failed);
        }

        let active: HashSet<PictureCanvasKey> = self.slots.keys().copied().collect();
        let next_slots = keyed_slots(placements, anim.allowed, viewer_zoomed, anim.has_anim);
        let diff = diff_slots(&active, next_slots);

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
        self.last_placements = placed_without_failed(placements, &failed);
        self.force_reconcile = false;
        self.update_pinned_anims(anim.has_anim, ops);
        (true, failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inline(id: u64, x: u16, y: u16, w: u16, h: u16, skip: u16, total: u16) -> PicturePlacement {
        PicturePlacement {
            id,
            anim_id: None,
            x,
            y,
            width: w,
            height: h,
            skip,
            total_rows: total,
            kind: PictureKind::Inline { play_mark: false },
            plays: false,
            gif_badge: false,
        }
    }

    fn no_anim<'a>() -> AnimContext<'a> {
        static NO: fn(u64) -> bool = |_| false;
        AnimContext {
            allowed: false,
            rev: 0,
            has_anim: &NO,
        }
    }

    #[test]
    fn band_rects_preserve_aspect_without_cropping_across_clips() {
        let scale = BackingScale::new(9.0, 18.0, 2.0);
        // 400x200 landscape bitmap in 20x10 cells (box 360x360 dev px at 2x).
        // Fitted image inside 360x360: 360x180 centered vertically -> y0 = 90, y1 = 270.
        let whole = picture_band_rects(400, 200, 20, 10, 0, 10, scale).unwrap();
        assert!(whole.non_empty);
        assert!(whole.canvas_w <= 400 && whole.canvas_h <= 200);
        assert_eq!(
            (whole.sx, whole.sy, whole.sw, whole.sh),
            (0.0, 0.0, 400.0, 200.0)
        );
        let on_screen_aspect = (whole.dw / f64::from(whole.canvas_w) * 360.0)
            / (whole.dh / f64::from(whole.canvas_h) * 360.0);
        assert!((on_screen_aspect - 2.0).abs() < 0.05, "{on_screen_aspect}");

        // Top-clipped (skip = 5, h = 5): visible band y in [180, 360], overlaps image [180, 270]
        // -> bottom half of source bitmap (sy = 100, sh = 100), drawn at top of canvas (dy = 0).
        let top_clipped = picture_band_rects(400, 200, 20, 5, 5, 10, scale).unwrap();
        assert!(top_clipped.non_empty);
        assert!(top_clipped.canvas_w <= 400 && top_clipped.canvas_h <= 200);
        assert!((top_clipped.sy - 100.0).abs() < 1e-6, "{top_clipped:?}");
        assert!((top_clipped.sh - 100.0).abs() < 1e-6, "{top_clipped:?}");
        assert!((top_clipped.dy - 0.0).abs() < 1e-6, "{top_clipped:?}");
        assert!((top_clipped.sw - 400.0).abs() < 1e-6, "{top_clipped:?}");

        // Bottom-clipped (skip = 0, h = 5): visible band y in [0, 180], overlaps image [90, 180]
        // -> top half of source bitmap (sy = 0, sh = 100), drawn at bottom half of canvas.
        let bot_clipped = picture_band_rects(400, 200, 20, 5, 0, 10, scale).unwrap();
        assert!(bot_clipped.non_empty);
        assert!((bot_clipped.sy - 0.0).abs() < 1e-6, "{bot_clipped:?}");
        assert!((bot_clipped.sh - 100.0).abs() < 1e-6, "{bot_clipped:?}");
        assert!(bot_clipped.dy > 0.0, "{bot_clipped:?}");

        // Both-clipped middle band (skip = 3, h = 4): visible band [108, 252], inside [90, 270].
        let mid = picture_band_rects(400, 200, 20, 4, 3, 10, scale).unwrap();
        assert!(mid.non_empty);
        assert!((mid.sy - 20.0).abs() < 1e-6, "{mid:?}");
        assert!((mid.sh - 160.0).abs() < 1e-6, "{mid:?}");
        assert!((mid.dy - 0.0).abs() < 1e-6, "{mid:?}");
        assert!((mid.dh - f64::from(mid.canvas_h)).abs() < 1e-6, "{mid:?}");

        // Portrait 80x240 in 10x12 cells (180x432 dev px at 2x): never crops, never upscales backing.
        let portrait = picture_band_rects(80, 240, 10, 12, 0, 12, scale).unwrap();
        assert!(portrait.non_empty);
        assert!(portrait.canvas_w <= 80 && portrait.canvas_h <= 240);
        assert_eq!(
            (portrait.sx, portrait.sy, portrait.sw, portrait.sh),
            (0.0, 0.0, 80.0, 240.0)
        );
        let p_aspect = (portrait.dw / f64::from(portrait.canvas_w) * 180.0)
            / (portrait.dh / f64::from(portrait.canvas_h) * 432.0);
        assert!((p_aspect - (80.0 / 240.0)).abs() < 0.02, "{p_aspect}");
    }

    fn geometry(w: u16, h: u16) -> PictureGeometry {
        PictureGeometry {
            x: 0,
            y: 0,
            w,
            h,
            skip: 0,
            total_rows: h,
        }
    }

    #[test]
    fn a_tiny_thumbnail_declared_large_gets_no_play_badge_and_does_not_panic() {
        // The review's case: an 8x8 thumbnail whose event declares 1920x1080, placed in a
        // 40x12 cell box. The backing canvas is capped at the bitmap (about 8x5), where the
        // badge's minimum size is larger than its maximum.
        let scale = BackingScale::new(9.0, 18.0, 2.0);
        let rects = picture_band_rects(8, 8, 40, 12, 0, 12, scale).unwrap();
        assert!(rects.canvas_w <= 8 && rects.canvas_h <= 8);
        assert!(play_mark_visible(0, 40, 12, 12));
        assert_eq!(play_badge(geometry(40, 12), scale, rects), None);
        // Only the bottom two rows of a picture 160 pixels wide: a canvas 16 pixels high.
        let band = picture_band_rects(160, 90, 40, 2, 10, 12, scale).unwrap();
        assert!(band.canvas_h < 20);
        assert!(play_mark_visible(10, 40, 2, 12));
        assert_eq!(play_badge(geometry(40, 2), scale, band), None);
    }

    #[test]
    fn the_play_badge_fits_the_canvas_for_every_size_or_is_left_out() {
        let sides = [1, 2, 7, 8, 16, 23, 24, 25, 39, 40, 64, 199, 200, 320, 1920];
        for scale in [
            BackingScale::new(9.0, 18.0, 2.0),
            BackingScale::new(7.5, 15.0, 1.0),
            BackingScale::new(10.0, 20.0, 3.0),
        ] {
            for src_w in sides {
                for src_h in sides {
                    for (w, total) in [(6, 2), (6, 12), (40, 2), (40, 12), (80, 30)] {
                        for h in 2..=total {
                            let skip = total - h;
                            let Some(rects) =
                                picture_band_rects(src_w, src_h, w, h, skip, total, scale)
                            else {
                                continue;
                            };
                            let Some(b) = play_badge(geometry(w, h), scale, rects) else {
                                continue;
                            };
                            let (cw, ch) = (f64::from(rects.canvas_w), f64::from(rects.canvas_h));
                            assert!(b.w >= 14.0 && b.h >= 10.0, "{src_w}x{src_h} in {w}x{h}");
                            let inside =
                                |at: f64, len: f64, room: f64| at >= 0.0 && at + len <= room + 1e-9;
                            assert!(inside(b.x, b.w, cw), "{src_w}x{src_h} in {w}x{h}");
                            assert!(inside(b.y, b.h, ch), "{src_w}x{src_h} in {w}x{h}");
                            assert!(b.radius >= 0.0 && b.radius <= b.h / 2.0);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn an_ordinary_video_thumbnail_keeps_its_play_badge() {
        let scale = BackingScale::new(9.0, 18.0, 2.0);
        let rects = picture_band_rects(320, 180, 40, 12, 0, 12, scale).unwrap();
        let badge = play_badge(geometry(40, 12), scale, rects).expect("a badge");
        assert!(badge.w >= 14.0 && badge.h >= 10.0);
        assert!(badge.y + badge.h <= f64::from(rects.canvas_h));
    }

    #[test]
    fn play_mark_visibility_checks_bottom_row_and_minimum_box() {
        assert!(play_mark_visible(0, 6, 2, 2));
        assert!(play_mark_visible(8, 10, 2, 10));
        assert!(!play_mark_visible(0, 10, 8, 10)); // bottom clipped
        assert!(!play_mark_visible(0, 5, 2, 2)); // too narrow
        assert!(!play_mark_visible(0, 10, 1, 1)); // too short
    }

    struct FakeHost {
        placements: Vec<PicturePlacement>,
        sizes: HashMap<u64, (u32, u32)>,
        failed: Vec<u64>,
        succeeded: Vec<u64>,
    }

    impl PictureHost for FakeHost {
        fn picture_placements(&self) -> &[PicturePlacement] {
            &self.placements
        }
        fn bitmap_size(&self, id: u64) -> Option<(u32, u32)> {
            self.sizes.get(&id).copied()
        }
        fn report_picture_canvas_failed(&mut self, id: u64) {
            self.failed.push(id);
        }
        fn report_picture_canvas_ok(&mut self, id: u64) {
            self.succeeded.push(id);
        }
    }

    #[derive(Clone)]
    struct FakeSlot {
        geom: PictureGeometry,
        backing: (u32, u32),
        still_id: u64,
    }

    #[derive(Default)]
    struct FakeOps {
        creates: usize,
        repaints: usize,
        geom_updates: usize,
        destroys: usize,
        fail_id: Option<u64>,
        pinned_calls: Vec<Vec<u64>>,
    }

    impl PictureSlotOps<FakeSlot> for FakeOps {
        fn geometry(slot: &FakeSlot) -> PictureGeometry {
            slot.geom
        }
        fn backing(slot: &FakeSlot) -> (u32, u32) {
            slot.backing
        }
        fn still_id(slot: &FakeSlot) -> u64 {
            slot.still_id
        }
        fn apply_geometry(&mut self, slot: &mut FakeSlot, geom: PictureGeometry) {
            if slot.geom != geom {
                slot.geom = geom;
                self.geom_updates += 1;
            }
        }
        fn create<H: PictureHost>(
            &mut self,
            host: &H,
            key: PictureCanvasKey,
            still_id: u64,
            geom: PictureGeometry,
            scale: BackingScale,
            viewer_transform: ViewerTransform,
        ) -> Option<FakeSlot> {
            if self.fail_id == Some(still_id) {
                return None;
            }
            let (sw, sh) = host.bitmap_size(still_id)?;
            let r = if key.is_viewer {
                viewer_zoomed_rects(sw, sh, geom.w, geom.h, scale, viewer_transform)?
            } else {
                picture_band_rects(sw, sh, geom.w, geom.h, geom.skip, geom.total_rows, scale)?
            };
            self.creates += 1;
            Some(FakeSlot {
                geom,
                backing: (r.canvas_w, r.canvas_h),
                still_id,
            })
        }
        fn repaint<H: PictureHost>(
            &mut self,
            slot: &mut FakeSlot,
            host: &H,
            key: PictureCanvasKey,
            geom: PictureGeometry,
            scale: BackingScale,
            viewer_transform: ViewerTransform,
        ) -> bool {
            if self.fail_id == Some(slot.still_id) {
                return false;
            }
            let Some((sw, sh)) = host.bitmap_size(slot.still_id) else {
                return false;
            };
            let Some(r) = (if key.is_viewer {
                viewer_zoomed_rects(sw, sh, geom.w, geom.h, scale, viewer_transform)
            } else {
                picture_band_rects(sw, sh, geom.w, geom.h, geom.skip, geom.total_rows, scale)
            }) else {
                return false;
            };
            slot.backing = (r.canvas_w, r.canvas_h);
            self.repaints += 1;
            true
        }
        fn set_pinned_anims(&mut self, anim_ids: &[u64]) {
            self.pinned_calls.push(anim_ids.to_vec());
        }
        fn destroy(&mut self, _slot: FakeSlot) {
            self.destroys += 1;
        }
    }

    #[test]
    fn keyed_reconciliation_reuses_on_scroll_repaints_on_clip_and_destroys_on_failure() {
        let mut slots = PictureSlots::default();
        let mut ops = FakeOps::default();
        let mut host = FakeHost {
            placements: vec![inline(10, 26, 10, 20, 8, 0, 8)],
            sizes: HashMap::from([(10, (400, 300)), (20, (400, 300))]),
            failed: Vec::new(),
            succeeded: Vec::new(),
        };
        let id = ViewerTransform::default();

        // Frame 1: create 1 slot.
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, id, no_anim(), &mut ops);
        assert_eq!(slots.len(), 1);
        assert_eq!(ops.creates, 1);
        assert_eq!(host.succeeded, vec![10]);

        // Frame 2: steady frame -> 0 DOM operations.
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, id, no_anim(), &mut ops);
        assert_eq!(
            (ops.creates, ops.repaints, ops.geom_updates, ops.destroys),
            (1, 0, 0, 0)
        );

        // Frame 3: whole picture scrolled up 3 rows -> updates CSS vars only, 0 repaints.
        host.placements = vec![inline(10, 26, 7, 20, 8, 0, 8)];
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, id, no_anim(), &mut ops);
        assert_eq!(
            (ops.creates, ops.repaints, ops.geom_updates, ops.destroys),
            (1, 0, 1, 0)
        );

        // Frame 4: clipped at top (skip = 2, h = 6) -> key changes, recreates band.
        host.placements = vec![inline(10, 26, 1, 20, 6, 2, 8)];
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, id, no_anim(), &mut ops);
        assert_eq!((ops.creates, ops.repaints, ops.destroys), (2, 0, 1));

        // Frame 5: duplicate picture 20 fails -> destroys ALL slots of id 20 and reports failure.
        ops.fail_id = Some(20);
        host.placements = vec![
            inline(20, 26, 2, 20, 4, 0, 4),
            inline(20, 26, 10, 20, 4, 0, 4),
        ];
        let failed = slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, id, no_anim(), &mut ops);
        assert_eq!(failed, vec![20]);
        assert_eq!(host.failed, vec![20]);
        assert_eq!(slots.len(), 0);
        assert!(!slots.contains_id(20));
    }

    #[test]
    fn viewer_zoomed_rects_handles_identity_zoom_pan_and_bounds() {
        let scale = BackingScale::new(10.0, 20.0, 2.0);
        // Box 20x10 cells -> 400x400 dev px. Image 4000x2000 (2:1).
        let base = picture_band_rects(4000, 2000, 20, 10, 0, 10, scale).unwrap();
        let ident =
            viewer_zoomed_rects(4000, 2000, 20, 10, scale, ViewerTransform::default()).unwrap();
        assert_eq!(ident, base);

        // 2x centered zoom: 1x fit is 400x200 in 400x400; 2x is 800x400 -> fills full 400x400
        // box, cropping left/right quarters of source (sx=1000, sw=2000, sy=0, sh=2000).
        let z2 = viewer_zoomed_rects(
            4000,
            2000,
            20,
            10,
            scale,
            ViewerTransform {
                scale: 2.0,
                pan_x_css: 0.0,
                pan_y_css: 0.0,
            },
        )
        .unwrap();
        assert!(z2.non_empty);
        assert_eq!((z2.canvas_w, z2.canvas_h), (400, 400));
        assert!((z2.sx - 1000.0).abs() < 1e-6, "{z2:?}");
        assert!((z2.sw - 2000.0).abs() < 1e-6, "{z2:?}");
        assert!((z2.sy - 0.0).abs() < 1e-6, "{z2:?}");
        assert!((z2.sh - 2000.0).abs() < 1e-6, "{z2:?}");
        assert!((z2.dx - 0.0).abs() < 1e-6, "{z2:?}");
        assert!((z2.dy - 0.0).abs() < 1e-6, "{z2:?}");
        assert!((z2.dw - 400.0).abs() < 1e-6, "{z2:?}");
        assert!((z2.dh - 400.0).abs() < 1e-6, "{z2:?}");

        // 5x centered zoom: zoom_w = 2000, zoom_h = 1000 -> crops center 400/2000 = 800 src_w,
        // 400/1000 = 800 src_h (sx=1600, sy=600, sw=800, sh=800).
        let z5 = viewer_zoomed_rects(
            4000,
            2000,
            20,
            10,
            scale,
            ViewerTransform {
                scale: 5.0,
                pan_x_css: 0.0,
                pan_y_css: 0.0,
            },
        )
        .unwrap();
        assert!((z5.sx - 1600.0).abs() < 1e-6, "{z5:?}");
        assert!((z5.sy - 600.0).abs() < 1e-6, "{z5:?}");
        assert!((z5.sw - 800.0).abs() < 1e-6, "{z5:?}");
        assert!((z5.sh - 800.0).abs() < 1e-6, "{z5:?}");

        // Panning right (+100 CSS px = +200 dev px) shifts image right, showing more of the left
        // side (sx decreases by 200 / (0.1 * 5) = 400 -> sx=1200).
        let panned = viewer_zoomed_rects(
            4000,
            2000,
            20,
            10,
            scale,
            ViewerTransform {
                scale: 5.0,
                pan_x_css: 100.0,
                pan_y_css: -50.0,
            },
        )
        .unwrap();
        assert!((panned.sx - 1200.0).abs() < 1e-6, "{panned:?}");
        assert!((panned.sy - 800.0).abs() < 1e-6, "{panned:?}");
        assert!((panned.sw - 800.0).abs() < 1e-6, "{panned:?}");
        assert!((panned.sh - 800.0).abs() < 1e-6, "{panned:?}");

        // Wide 3:1 image (1200x400) inside a tall portrait phone box (1080x1920 dev px) keeps
        // full device-pixel backing across zoom scales (never crushed by the short height axis
        // and never reallocating backing dimensions as scale changes).
        let phone = BackingScale::new(10.0, 20.0, 3.0);
        let wide_15 = viewer_zoomed_rects(
            1200,
            400,
            36,
            32,
            phone,
            ViewerTransform {
                scale: 1.5,
                pan_x_css: 0.0,
                pan_y_css: 0.0,
            },
        )
        .unwrap();
        let wide_30 = viewer_zoomed_rects(
            1200,
            400,
            36,
            32,
            phone,
            ViewerTransform {
                scale: 3.0,
                pan_x_css: 0.0,
                pan_y_css: 0.0,
            },
        )
        .unwrap();
        assert_eq!((wide_15.canvas_w, wide_15.canvas_h), (1080, 1920));
        assert_eq!((wide_30.canvas_w, wide_30.canvas_h), (1080, 1920));

        // Transform change repaints ONLY viewer slot without touching inline slots.
        let mut slots = PictureSlots::default();
        let mut ops = FakeOps::default();
        let mut host = FakeHost {
            placements: vec![
                inline(10, 0, 0, 10, 5, 0, 5),
                PicturePlacement {
                    id: 99,
                    anim_id: None,
                    x: 1,
                    y: 1,
                    width: 20,
                    height: 10,
                    skip: 0,
                    total_rows: 10,
                    kind: PictureKind::Viewer,
                    plays: false,
                    gif_badge: false,
                },
            ],
            sizes: HashMap::from([(10, (400, 300)), (99, (4000, 2000))]),
            failed: Vec::new(),
            succeeded: Vec::new(),
        };
        slots.sync_with_host(
            &mut host,
            (10.0, 20.0),
            2.0,
            1,
            ViewerTransform::default(),
            no_anim(),
            &mut ops,
        );
        assert_eq!((ops.creates, ops.repaints), (2, 0));
        slots.sync_with_host(
            &mut host,
            (10.0, 20.0),
            2.0,
            1,
            ViewerTransform {
                scale: 2.0,
                pan_x_css: 0.0,
                pan_y_css: 0.0,
            },
            no_anim(),
            &mut ops,
        );
        assert_eq!((ops.creates, ops.repaints), (2, 1));
    }

    #[test]
    fn release_ids_destroys_only_matching_slots_and_resyncs_cleanly() {
        let mut slots = PictureSlots::default();
        let mut ops = FakeOps::default();
        let mut host = FakeHost {
            placements: vec![
                inline(10, 26, 2, 20, 6, 0, 6),
                inline(20, 26, 10, 20, 6, 0, 6),
            ],
            sizes: HashMap::from([(10, (400, 300)), (20, (400, 300))]),
            failed: Vec::new(),
            succeeded: Vec::new(),
        };
        let ident = ViewerTransform::default();
        slots.sync_with_host(&mut host, (9.0, 18.0), 2.0, 1, ident, no_anim(), &mut ops);
        assert_eq!(slots.len(), 2);
        assert_eq!(ops.destroys, 0);

        // Fast room leave releases inline picture 10 before the next animation frame draws.
        slots.release_ids(&[10], &mut ops);
        assert_eq!(slots.len(), 1);
        assert!(!slots.contains_id(10));
        assert!(slots.contains_id(20));
        assert_eq!(ops.destroys, 1);

        // Next frame only carries remaining picture 20: steady, zero extra DOM churn.
        host.placements = vec![inline(20, 26, 10, 20, 6, 0, 6)];
        slots.sync_with_host(&mut host, (9.0, 18.0), 2.0, 1, ident, no_anim(), &mut ops);
        assert_eq!((ops.creates, ops.destroys), (2, 1));

        // Re-entering a room that places 10 again creates it cleanly.
        host.placements = vec![
            inline(10, 26, 2, 20, 6, 0, 6),
            inline(20, 26, 10, 20, 6, 0, 6),
        ];
        slots.sync_with_host(&mut host, (9.0, 18.0), 2.0, 1, ident, no_anim(), &mut ops);
        assert_eq!(slots.len(), 2);
        assert_eq!(ops.creates, 3);
    }

    #[test]
    fn gif_badge_geometry_fits_or_is_left_out_and_playing_swaps_cleanly() {
        let scale = BackingScale::new(9.0, 18.0, 2.0);
        // Tiny thumbnail declared large never panics.
        let tiny = picture_band_rects(8, 8, 40, 12, 0, 12, scale).unwrap();
        assert_eq!(gif_badge_rect(geometry(40, 12), scale, tiny), None);
        // Ordinary animated thumbnail gets a bottom-right GIF badge.
        let normal = picture_band_rects(320, 180, 40, 12, 0, 12, scale).unwrap();
        assert!(gif_badge_visible(0, 40, 12, 12));
        let badge = gif_badge_rect(geometry(40, 12), scale, normal).expect("gif badge");
        assert!(badge.w >= 24.0 && badge.h >= 10.0);
        assert!(badge.x + badge.w <= f64::from(normal.canvas_w) + 1e-9);
        assert!(badge.y + badge.h <= f64::from(normal.canvas_h) + 1e-9);

        // Playing flips cleanly on focus/hidden, anim_rev, and viewer zoom without churn on steady frames.
        let mut slots = PictureSlots::default();
        let mut ops = FakeOps::default();
        let mut host = FakeHost {
            placements: vec![PicturePlacement {
                id: 77,
                anim_id: Some(770),
                x: 1,
                y: 1,
                width: 20,
                height: 10,
                skip: 0,
                total_rows: 10,
                kind: PictureKind::Viewer,
                plays: true,
                gif_badge: false,
            }],
            sizes: HashMap::from([(77, (240, 160))]),
            failed: Vec::new(),
            succeeded: Vec::new(),
        };
        let has_blob = |aid: u64| aid == 770;
        let ident = ViewerTransform::default();
        let anim_on = AnimContext {
            allowed: true,
            rev: 1,
            has_anim: &has_blob,
        };
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim_on, &mut ops);
        assert_eq!((ops.creates, ops.destroys), (1, 0));
        assert!(slots.slots.keys().all(|k| k.playing));

        // Steady frame -> zero DOM operations.
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim_on, &mut ops);
        assert_eq!((ops.creates, ops.destroys, ops.repaints), (1, 0, 0));

        // Zoom in viewer -> swaps animated slot back to still canvas.
        let zoomed = ViewerTransform {
            scale: 2.0,
            pan_x_css: 0.0,
            pan_y_css: 0.0,
        };
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, zoomed, anim_on, &mut ops);
        assert_eq!((ops.creates, ops.destroys), (2, 1));
        assert!(slots.slots.keys().all(|k| !k.playing));

        // Return to 1x -> swaps back to animated slot.
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim_on, &mut ops);
        assert_eq!((ops.creates, ops.destroys), (3, 2));
        assert!(slots.slots.keys().all(|k| k.playing));

        // Background/hidden -> destroys animated slot, mounts still canvas.
        let anim_off = AnimContext {
            allowed: false,
            rev: 1,
            has_anim: &has_blob,
        };
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim_off, &mut ops);
        assert_eq!((ops.creates, ops.destroys), (4, 3));
        assert!(slots.slots.keys().all(|k| !k.playing));

        // Re-allow -> animates again; release_all_anims tears down cleanly.
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim_on, &mut ops);
        assert!(slots.slots.keys().all(|k| k.playing));
        slots.release_all_anims(&mut ops);
        assert_eq!(slots.len(), 0);
    }

    #[test]
    fn release_anim_ids_remounts_still_canvas_when_anim_rev_already_bumped() {
        let mut slots = PictureSlots::default();
        let mut ops = FakeOps::default();
        let mut host = FakeHost {
            placements: vec![PicturePlacement {
                id: 88,
                anim_id: Some(880),
                x: 1,
                y: 1,
                width: 20,
                height: 10,
                skip: 0,
                total_rows: 10,
                kind: PictureKind::Inline { play_mark: false },
                plays: true,
                gif_badge: false,
            }],
            sizes: HashMap::from([(88, (240, 160))]),
            failed: Vec::new(),
            succeeded: Vec::new(),
        };
        let ident = ViewerTransform::default();
        let has_88 = |aid: u64| aid == 880;
        slots.sync_with_host(
            &mut host,
            (9.0, 18.0),
            1.0,
            1,
            ident,
            AnimContext {
                allowed: true,
                rev: 5,
                has_anim: &has_88,
            },
            &mut ops,
        );
        assert_eq!((ops.creates, ops.destroys), (1, 0));
        assert!(
            slots
                .slots
                .keys()
                .all(|k| k.anim_id == Some(880) && k.playing)
        );

        // Mimic `BitmapStore::insert_anim_blob` bumping `anim_rev` 5 -> 6 and evicting 880.
        slots.release_anim_ids(&[880], &mut ops);
        assert_eq!(slots.len(), 0);
        assert_eq!(ops.destroys, 1);

        let no_88 = |_aid: u64| false;
        slots.sync_with_host(
            &mut host,
            (9.0, 18.0),
            1.0,
            1,
            ident,
            AnimContext {
                allowed: true,
                rev: 6,
                has_anim: &no_88,
            },
            &mut ops,
        );
        assert_eq!(slots.len(), 1);
        assert_eq!(ops.creates, 2);
        assert!(slots.slots.keys().any(|k| k.id == 88 && !k.playing));
    }

    #[test]
    fn release_all_anims_remounts_all_placements_as_still_when_disallowed() {
        let mut slots = PictureSlots::default();
        let mut ops = FakeOps::default();
        let mut host = FakeHost {
            placements: vec![
                PicturePlacement {
                    id: 1,
                    anim_id: Some(101),
                    x: 1,
                    y: 1,
                    width: 20,
                    height: 8,
                    skip: 0,
                    total_rows: 8,
                    kind: PictureKind::Inline { play_mark: false },
                    plays: true,
                    gif_badge: false,
                },
                PicturePlacement {
                    id: 2,
                    anim_id: Some(102),
                    x: 1,
                    y: 10,
                    width: 20,
                    height: 8,
                    skip: 0,
                    total_rows: 8,
                    kind: PictureKind::Inline { play_mark: false },
                    plays: true,
                    gif_badge: false,
                },
            ],
            sizes: HashMap::from([(1, (240, 160)), (2, (240, 160))]),
            failed: Vec::new(),
            succeeded: Vec::new(),
        };
        let ident = ViewerTransform::default();
        let has_both = |aid: u64| aid == 101 || aid == 102;
        slots.sync_with_host(
            &mut host,
            (9.0, 18.0),
            1.0,
            1,
            ident,
            AnimContext {
                allowed: true,
                rev: 3,
                has_anim: &has_both,
            },
            &mut ops,
        );
        assert_eq!(slots.len(), 2);
        assert!(slots.slots.keys().all(|k| k.playing));

        slots.release_all_anims(&mut ops);
        assert_eq!(slots.len(), 0);
        assert_eq!(ops.destroys, 2);

        slots.sync_with_host(
            &mut host,
            (9.0, 18.0),
            1.0,
            1,
            ident,
            AnimContext {
                allowed: false,
                rev: 3,
                has_anim: &has_both,
            },
            &mut ops,
        );
        assert_eq!(slots.len(), 2);
        assert_eq!(ops.creates, 4);
        assert!(slots.slots.keys().any(|k| k.id == 1 && !k.playing));
        assert!(slots.slots.keys().any(|k| k.id == 2 && !k.playing));
    }

    #[test]
    fn playing_slot_reuses_across_clipped_scroll_rows_and_bitmap_reload() {
        let mut slots = PictureSlots::default();
        let mut ops = FakeOps::default();
        let mut host = FakeHost {
            placements: vec![PicturePlacement {
                id: 10,
                anim_id: Some(500),
                x: 4,
                y: 0,
                width: 20,
                height: 8,
                skip: 0,
                total_rows: 8,
                kind: PictureKind::Inline { play_mark: false },
                plays: true,
                gif_badge: false,
            }],
            sizes: HashMap::from([(10, (240, 160)), (11, (240, 160))]),
            failed: Vec::new(),
            succeeded: Vec::new(),
        };
        let ident = ViewerTransform::default();
        let has_500 = |aid: u64| aid == 500;
        let anim = AnimContext {
            allowed: true,
            rev: 1,
            has_anim: &has_500,
        };

        // Initial mount creates 1 slot and pins anim_id 500.
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
        assert_eq!((ops.creates, ops.destroys, ops.geom_updates), (1, 0, 0));
        assert_eq!(ops.pinned_calls, vec![vec![500]]);

        // Steady frame: zero extra pin updates or DOM work.
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
        assert_eq!(ops.pinned_calls.len(), 1);

        // Scroll row-by-row across the top edge (skip 1..6, height 7..2) and bottom edge.
        for skip in 1..=6u16 {
            let h = 8 - skip;
            host.placements[0].skip = skip;
            host.placements[0].height = h;
            slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
        }
        assert_eq!((ops.creates, ops.destroys), (1, 0));
        assert_eq!(ops.geom_updates, 6);
        assert_eq!(ops.pinned_calls.len(), 1);

        // Bottom clip edge (skip = 0, height = 7..2, y moving down).
        for h in (2..=7u16).rev() {
            host.placements[0].skip = 0;
            host.placements[0].y = 20 - h;
            host.placements[0].height = h;
            slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
        }
        assert_eq!((ops.creates, ops.destroys), (1, 0));
        assert_eq!(ops.geom_updates, 12);

        // Releasing still bitmap 10 and reloading as bitmap 11 keeps the playing slot alive.
        slots.release_ids(&[10], &mut ops);
        assert_eq!(slots.len(), 1);
        assert_eq!((ops.creates, ops.destroys), (1, 0));
        host.placements[0].id = 11;
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
        assert_eq!((ops.creates, ops.destroys), (1, 0));

        // Room switch releases bitmap 11 and next frame has empty placements: must destroy
        // the retained playing slot and unpin anim_id 500 even though `last_placements` was
        // emptied by `release_ids`.
        slots.release_ids(&[11], &mut ops);
        host.placements.clear();
        slots.sync_with_host(&mut host, (9.0, 18.0), 1.0, 1, ident, anim, &mut ops);
        assert_eq!(slots.len(), 0);
        assert_eq!((ops.creates, ops.destroys), (1, 1));
        assert_eq!(ops.pinned_calls.last(), Some(&vec![]));
    }

    #[test]
    fn paused_placements_stay_pinned_and_avoid_evict_refetch_loop() {
        use std::cell::RefCell;
        use std::rc::Rc;

        use crate::bitmaps::AnimBlobCache;

        // 1. With `allowed: false`, placed anim_ids with blobs stay pinned, and
        //    `release_all_anims` leaves pins intact.
        let mut slots = PictureSlots::default();
        let mut ops = FakeOps::default();
        let mut host = FakeHost {
            placements: vec![
                PicturePlacement {
                    id: 1,
                    anim_id: Some(101),
                    x: 1,
                    y: 1,
                    width: 20,
                    height: 8,
                    skip: 0,
                    total_rows: 8,
                    kind: PictureKind::Inline { play_mark: false },
                    plays: true,
                    gif_badge: false,
                },
                PicturePlacement {
                    id: 2,
                    anim_id: Some(102),
                    x: 1,
                    y: 10,
                    width: 20,
                    height: 8,
                    skip: 0,
                    total_rows: 8,
                    kind: PictureKind::Inline { play_mark: false },
                    plays: true,
                    gif_badge: false,
                },
                PicturePlacement {
                    id: 3,
                    anim_id: Some(103),
                    x: 1,
                    y: 19,
                    width: 20,
                    height: 8,
                    skip: 0,
                    total_rows: 8,
                    kind: PictureKind::Inline { play_mark: false },
                    plays: false,
                    gif_badge: true,
                },
            ],
            sizes: HashMap::from([(1, (240, 160)), (2, (240, 160)), (3, (240, 160))]),
            failed: Vec::new(),
            succeeded: Vec::new(),
        };
        let has_101_102 = |aid: u64| aid == 101 || aid == 102;
        let ident = ViewerTransform::default();
        slots.sync_with_host(
            &mut host,
            (9.0, 18.0),
            1.0,
            1,
            ident,
            AnimContext {
                allowed: true,
                rev: 1,
                has_anim: &has_101_102,
            },
            &mut ops,
        );
        assert_eq!(ops.pinned_calls, vec![vec![101, 102]]);
        slots.release_all_anims(&mut ops);
        assert_eq!(
            ops.pinned_calls,
            vec![vec![101, 102]],
            "release_all_anims must leave pins intact"
        );
        slots.sync_with_host(
            &mut host,
            (9.0, 18.0),
            1.0,
            1,
            ident,
            AnimContext {
                allowed: false,
                rev: 1,
                has_anim: &has_101_102,
            },
            &mut ops,
        );
        assert_eq!(
            ops.pinned_calls,
            vec![vec![101, 102]],
            "allowed: false must keep placed anim_ids with blobs pinned"
        );

        // 2. 50-frame paused loop with real AnimBlobCache(3, 1000) and 4 placed GIFs:
        //    pinned placed IDs refuse eviction so requests stay bounded at 4 (zero loop).
        struct PinnedOps {
            cache: Rc<RefCell<AnimBlobCache<()>>>,
            inner: FakeOps,
        }
        impl PictureSlotOps<FakeSlot> for PinnedOps {
            fn geometry(slot: &FakeSlot) -> PictureGeometry {
                slot.geom
            }
            fn backing(slot: &FakeSlot) -> (u32, u32) {
                slot.backing
            }
            fn still_id(slot: &FakeSlot) -> u64 {
                slot.still_id
            }
            fn apply_geometry(&mut self, slot: &mut FakeSlot, geom: PictureGeometry) {
                self.inner.apply_geometry(slot, geom);
            }
            fn create<H: PictureHost>(
                &mut self,
                host: &H,
                key: PictureCanvasKey,
                still_id: u64,
                geom: PictureGeometry,
                scale: BackingScale,
                viewer_transform: ViewerTransform,
            ) -> Option<FakeSlot> {
                self.inner
                    .create(host, key, still_id, geom, scale, viewer_transform)
            }
            fn repaint<H: PictureHost>(
                &mut self,
                slot: &mut FakeSlot,
                host: &H,
                key: PictureCanvasKey,
                geom: PictureGeometry,
                scale: BackingScale,
                viewer_transform: ViewerTransform,
            ) -> bool {
                self.inner
                    .repaint(slot, host, key, geom, scale, viewer_transform)
            }
            fn set_pinned_anims(&mut self, anim_ids: &[u64]) {
                self.cache.borrow_mut().set_pinned(anim_ids);
            }
            fn destroy(&mut self, slot: FakeSlot) {
                self.inner.destroy(slot);
            }
        }

        let cache = Rc::new(RefCell::new(AnimBlobCache::with_limits(3, 1000)));
        let mut paused_slots = PictureSlots::default();
        let mut paused_ops = PinnedOps {
            cache: Rc::clone(&cache),
            inner: FakeOps::default(),
        };
        let mut paused_host = FakeHost {
            placements: (1..=4u64)
                .map(|i| PicturePlacement {
                    id: i,
                    anim_id: Some(i * 100),
                    x: 1,
                    y: (i as u16) * 5,
                    width: 20,
                    height: 4,
                    skip: 0,
                    total_rows: 4,
                    kind: PictureKind::Inline { play_mark: false },
                    plays: false,
                    gif_badge: true,
                })
                .collect(),
            sizes: HashMap::from([
                (1, (240, 160)),
                (2, (240, 160)),
                (3, (240, 160)),
                (4, (240, 160)),
            ]),
            failed: Vec::new(),
            succeeded: Vec::new(),
        };
        let mut no_room = HashSet::new();
        let mut total_requests = 0usize;
        for _ in 0..50 {
            let rev = cache.borrow().rev();
            let present: Vec<u64> = paused_host
                .placements
                .iter()
                .filter_map(|p| p.anim_id.filter(|&aid| cache.borrow().contains(aid)))
                .collect();
            for p in &mut paused_host.placements {
                let has = p.anim_id.is_some_and(|aid| present.contains(&aid));
                p.plays = has;
                p.gif_badge = !has;
            }
            let has_in_cache = |aid: u64| present.contains(&aid);
            paused_slots.sync_with_host(
                &mut paused_host,
                (9.0, 18.0),
                1.0,
                1,
                ident,
                AnimContext {
                    allowed: false,
                    rev,
                    has_anim: &has_in_cache,
                },
                &mut paused_ops,
            );
            let mut to_fetch = Vec::new();
            for p in &paused_host.placements {
                let aid = p.anim_id.unwrap();
                if !cache.borrow().contains(aid) && !no_room.contains(&aid) {
                    to_fetch.push(aid);
                }
            }
            if let Some(&aid) = to_fetch.first() {
                total_requests += 1;
                let outcome = cache.borrow_mut().insert(aid, (), 100);
                if !outcome.evicted.is_empty() {
                    paused_slots.release_anim_ids(&outcome.evicted, &mut paused_ops);
                    no_room.clear();
                }
                if !outcome.stored {
                    no_room.insert(aid);
                }
            }
        }
        assert_eq!(cache.borrow().len(), 3);
        assert_eq!(total_requests, 4);
        assert!(cache.borrow().contains(100));
        assert!(cache.borrow().contains(200));
        assert!(cache.borrow().contains(300));
        assert!(!cache.borrow().contains(400));
        assert!(no_room.contains(&400));
        assert_eq!(
            paused_host
                .placements
                .iter()
                .filter(|p| !p.plays && p.gif_badge)
                .count(),
            1
        );
    }

    #[test]
    fn dpr_watch_state_rearms_after_consumed_even_on_a_b_a_transition() {
        let mut watch = DprWatchState::default();
        assert!(watch.needs_arm(2.0));
        watch.mark_armed(2.0);
        assert!(!watch.needs_arm(2.0));
        assert!(watch.needs_arm(1.0));

        watch.on_fired();
        assert!(watch.needs_arm(2.0));
        watch.mark_armed(2.0);
        assert!(!watch.needs_arm(2.0));

        watch.clear();
        assert!(watch.needs_arm(2.0));
    }
}
