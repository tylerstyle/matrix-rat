//! Pure keyed-reconciliation and geometry rules for the browser's avatar `<canvas>` layer
//! (built and unit-tested natively in `cargo test --workspace`; DOM wiring lives in
//! `avatars_dom`).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use matrix_rat_engine::engine::{App, AvatarKind, AvatarPlacement};

/// Which vertical edge(s) of a multi-row avatar (4×2 room preview) are scrolled out of
/// view, so CSS keeps visible outer corners rounded and cuts clipped edges flat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipEdge {
    None,
    Top,
    Bottom,
    Both,
}

impl ClipEdge {
    /// CSS modifier class applied alongside `mr-avatar` and `mr-avatar-user`/`mr-avatar-room`.
    pub const fn class_name(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Top => Some("mr-avatar-clip-top"),
            Self::Bottom => Some("mr-avatar-clip-bottom"),
            Self::Both => Some("mr-avatar-clip-both"),
        }
    }
}

/// Returns which vertical edge(s) of an avatar of `total_rows` are clipped away.
pub const fn clip_edge(skip: u16, area_rows: u16, total_rows: u16) -> ClipEdge {
    let total = if total_rows < area_rows {
        area_rows
    } else {
        total_rows
    };
    let clipped_top = skip > 0;
    let clipped_bottom = skip.saturating_add(area_rows) < total;
    match (clipped_top, clipped_bottom) {
        (false, false) => ClipEdge::None,
        (true, false) => ClipEdge::Top,
        (false, true) => ClipEdge::Bottom,
        (true, true) => ClipEdge::Both,
    }
}

/// CSS class for the avatar's shape: circular for users, rounded square for rooms/spaces.
pub const fn kind_class(kind: AvatarKind) -> &'static str {
    match kind {
        AvatarKind::User => "mr-avatar-user",
        AvatarKind::Room => "mr-avatar-room",
    }
}

/// Stable key for reusing one `<canvas>` across frames (such as scrolling a room list).
///
/// Includes the decoded entry's opaque `avatar_id` and vertical clip slice so moving an
/// avatar across grid cells updates only CSS custom properties without re-running
/// `putImageData`, while changing the visible clip slice or reloading an evicted avatar
/// repaints cleanly. `occurrence` disambiguates multiple placements of the same avatar in
/// one frame (e.g. two rooms sharing one `mxc://` picture).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CanvasKey {
    pub avatar_id: u64,
    pub skip: u16,
    pub area_rows: u16,
    pub total_rows: u16,
    pub occurrence: u16,
}

/// Grid-cell geometry and shape of one placed `<canvas>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotGeometry {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub kind: AvatarKind,
}

impl SlotGeometry {
    pub const fn from_placement(p: AvatarPlacement) -> Self {
        Self {
            x: p.x,
            y: p.y,
            w: p.width,
            h: p.height,
            kind: p.kind,
        }
    }
}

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

/// Backing-store dimensions `(dst_w, dst_h)` for a canvas covering `tile_cols × tile_rows`
/// grid cells at `scale`, capped uniformly at the source pixel slice `(src_w, src_h)`.
///
/// Both axes are scaled by the same cap factor (`min(src_w / dev_w, src_h / dev_h, 1.0)`)
/// so the canvas preserves the tile's aspect ratio even when only one axis exceeds the
/// source size — avoiding a double crop between `cover_crop` and CSS `object-fit: cover`.
pub fn backing_size(
    src_w: u32,
    src_h: u32,
    tile_cols: u16,
    tile_rows: u16,
    scale: BackingScale,
) -> Option<(u32, u32)> {
    if src_w == 0 || src_h == 0 || tile_cols == 0 || tile_rows == 0 {
        return None;
    }
    let cw = f64::from(scale.cell_w());
    let ch = f64::from(scale.cell_h());
    if cw <= 0.0 || ch <= 0.0 {
        return Some((src_w, src_h));
    }
    let dpr = scale.dpr();
    let dev_w = (f64::from(tile_cols) * cw * dpr).max(1.0);
    let dev_h = (f64::from(tile_rows) * ch * dpr).max(1.0);
    let cap = (f64::from(src_w) / dev_w)
        .min(f64::from(src_h) / dev_h)
        .min(1.0);
    let dst_w = (dev_w * cap).round().max(1.0).min(f64::from(src_w)) as u32;
    let dst_h = (dev_h * cap).round().max(1.0).min(f64::from(src_h)) as u32;
    Some((dst_w, dst_h))
}

/// Center-crop source rectangle `(sx, sy, sw, sh)` inside `(src_w, src_h)` matching the
/// aspect ratio of `(dst_w, dst_h)` (equivalent to CSS `object-fit: cover`).
pub fn cover_crop(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (f64, f64, f64, f64) {
    let sw = f64::from(src_w);
    let sh = f64::from(src_h);
    let dw = f64::from(dst_w.max(1));
    let dh = f64::from(dst_h.max(1));
    let src_aspect = sw / sh;
    let dst_aspect = dw / dh;
    if (src_aspect - dst_aspect).abs() < 1e-6 {
        (0.0, 0.0, sw, sh)
    } else if src_aspect > dst_aspect {
        let crop_w = sh * dst_aspect;
        ((sw - crop_w) * 0.5, 0.0, crop_w, sh)
    } else {
        let crop_h = sw / dst_aspect;
        (0.0, (sh - crop_h) * 0.5, sw, crop_h)
    }
}

/// The pixels of a tile's canvas: the [`cover_crop`] of the packed RGBA8 `src`
/// (`src_w × src_h`, straight alpha) scaled to `dst_w × dst_h`, as straight-alpha RGBA8
/// ready for `putImageData`.
///
/// The page used to stage the source on one canvas shared by every paint and `drawImage`
/// it into the tile; Safari on the iPad then painted some tiles with the next paint's
/// pixels (the adjacent room's picture). Scaling here leaves no canvas-to-canvas copy.
///
/// Each destination pixel is the area-weighted mean of the source pixels it covers, with
/// colours weighted by their alpha (premultiplied), so transparent pixels do not darken
/// the edges. Area averaging is the filter for shrinking: no ringing, no skipped pixels.
/// `None` for empty sizes or a buffer shorter than `src_w × src_h` pixels; at the same
/// size, the source itself (borrowed, not copied).
pub fn scale_cover(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Option<Cow<'_, [u8]>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return None;
    }
    let (sw_px, sh_px) = (usize::try_from(src_w).ok()?, usize::try_from(src_h).ok()?);
    let (dw_px, dh_px) = (usize::try_from(dst_w).ok()?, usize::try_from(dst_h).ok()?);
    let src_len = sw_px.checked_mul(sh_px)?.checked_mul(4)?;
    let src = src.get(..src_len)?;
    if dst_w == src_w && dst_h == src_h {
        // The same size is the same aspect, so nothing is cropped either.
        return Some(Cow::Borrowed(src));
    }
    let (sx, sy, sw, sh) = cover_crop(src_w, src_h, dst_w, dst_h);
    let cols = area_weights(sx, sw, sw_px, dw_px);
    let rows = area_weights(sy, sh, sh_px, dh_px);
    let mut out = Vec::with_capacity(dw_px.checked_mul(dh_px)?.checked_mul(4)?);
    for row in &rows {
        for col in &cols {
            let mut sum = [0.0_f64; 4];
            for &(y, wy) in row {
                for &(x, wx) in col {
                    let at = (y * sw_px + x) * 4;
                    let px = &src[at..at + 4];
                    let w = wx * wy;
                    let alpha = f64::from(px[3]);
                    sum[0] += w * f64::from(px[0]) * alpha;
                    sum[1] += w * f64::from(px[1]) * alpha;
                    sum[2] += w * f64::from(px[2]) * alpha;
                    sum[3] += w * alpha;
                }
            }
            let alpha = sum[3];
            let channel = |premultiplied: f64| -> u8 {
                if alpha <= 0.0 {
                    0
                } else {
                    (premultiplied / alpha).round().clamp(0.0, 255.0) as u8
                }
            };
            out.extend_from_slice(&[
                channel(sum[0]),
                channel(sum[1]),
                channel(sum[2]),
                alpha.round().clamp(0.0, 255.0) as u8,
            ]);
        }
    }
    Some(Cow::Owned(out))
}

/// For each of `dst_len` destination pixels along one axis, the source pixels under it
/// and their share of it: the span `start .. start + len` (in source pixels, from
/// [`cover_crop`]) cut into `dst_len` equal parts. The shares of one pixel add up to 1.
fn area_weights(start: f64, len: f64, src_len: usize, dst_len: usize) -> Vec<Vec<(usize, f64)>> {
    let last = src_len.saturating_sub(1);
    let step = len / dst_len as f64;
    (0..dst_len)
        .map(|i| {
            let lo = (start + step * i as f64).clamp(0.0, src_len as f64);
            let hi = (lo + step).clamp(0.0, src_len as f64);
            let mut parts = Vec::new();
            let mut j = lo.floor() as usize;
            while (j as f64) < hi && j <= last {
                let cover = hi.min(j as f64 + 1.0) - lo.max(j as f64);
                if cover > 0.0 {
                    parts.push((j, cover));
                }
                j += 1;
            }
            let total: f64 = parts.iter().map(|&(_, w)| w).sum();
            if total > 0.0 {
                for part in &mut parts {
                    part.1 /= total;
                }
            } else {
                // A span narrower than float rounding: the nearest pixel.
                parts.push(((lo as usize).min(last), 1.0));
            }
            parts
        })
        .collect()
}

/// Filters `placements` to those whose ids did not fail canvas creation, so failed
/// avatars are never counted as placed in `last_placements`.
pub fn placed_without_failed(
    placements: &[AvatarPlacement],
    failed_ids: &[u64],
) -> Vec<AvatarPlacement> {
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

/// Visible pixel slice `(src_y, slice_h, byte_start, byte_end)` inside a packed RGBA8
/// buffer of `img_w × img_h` pixels for a placement with `(skip, area_rows, total_rows)`.
///
/// For whole avatars (`skip == 0 && area_rows >= total_rows`), returns the full image
/// `(0, img_h, 0, img_w * img_h * 4)`. Returns `None` if dimensions are empty or overflow.
pub fn pixel_slice(
    img_w: u32,
    img_h: u32,
    skip: u16,
    area_rows: u16,
    total_rows: u16,
) -> Option<(u32, u32, usize, usize)> {
    if img_w == 0 || img_h == 0 || area_rows == 0 {
        return None;
    }
    let row_bytes = usize::try_from(img_w).ok()?.checked_mul(4)?;
    let total = u32::from(total_rows.max(area_rows));
    let (y0, h) = if skip == 0 && u32::from(area_rows) >= total {
        (0, img_h)
    } else {
        let start = ((u64::from(skip) * u64::from(img_h)) / u64::from(total))
            .min(u64::from(img_h.saturating_sub(1))) as u32;
        let end = ((u64::from(skip).saturating_add(u64::from(area_rows)) * u64::from(img_h))
            / u64::from(total))
        .min(u64::from(img_h)) as u32;
        let height = end.saturating_sub(start).max(1).min(img_h - start);
        (start, height)
    };
    let byte_start = usize::try_from(y0).ok()?.checked_mul(row_bytes)?;
    let byte_len = usize::try_from(h).ok()?.checked_mul(row_bytes)?;
    let byte_end = byte_start.checked_add(byte_len)?;
    Some((y0, h, byte_start, byte_end))
}

/// Maps a frame's placements to unique [`CanvasKey`]s and [`SlotGeometry`] values.
pub fn keyed_slots(placements: &[AvatarPlacement]) -> Vec<(CanvasKey, SlotGeometry)> {
    let mut seen: HashMap<(u64, u16, u16, u16), u16> = HashMap::with_capacity(placements.len());
    let mut out = Vec::with_capacity(placements.len());
    for &p in placements {
        let base = (p.id, p.skip, p.height, p.total_rows.max(p.height));
        let count = seen.entry(base).or_insert(0);
        let occurrence = *count;
        *count = count.saturating_add(1);
        out.push((
            CanvasKey {
                avatar_id: base.0,
                skip: base.1,
                area_rows: base.2,
                total_rows: base.3,
                occurrence,
            },
            SlotGeometry::from_placement(p),
        ));
    }
    out
}

/// Result of reconciling the previous frame's active keys against the current frame's
/// placements.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct AvatarDiff {
    pub remove: Vec<CanvasKey>,
    pub create: Vec<(CanvasKey, SlotGeometry)>,
    pub update: Vec<(CanvasKey, SlotGeometry)>,
}

/// Computes the minimal DOM changes between `last_placements` (already mirrored in
/// `active_keys`) and `next_placements`.
///
/// Returns `None` when placements are identical to the previous frame so the caller does
/// zero DOM work on steady frames.
pub fn diff_placements(
    last_placements: &[AvatarPlacement],
    active_keys: &HashSet<CanvasKey>,
    next_placements: &[AvatarPlacement],
) -> Option<AvatarDiff> {
    if last_placements == next_placements {
        return None;
    }
    let next_slots = keyed_slots(next_placements);
    let mut keep = HashSet::with_capacity(next_slots.len());
    let mut diff = AvatarDiff::default();
    for (key, geom) in next_slots {
        keep.insert(key);
        if active_keys.contains(&key) {
            diff.update.push((key, geom));
        } else {
            diff.create.push((key, geom));
        }
    }
    for &key in active_keys {
        if !keep.contains(&key) {
            diff.remove.push(key);
        }
    }
    Some(diff)
}

/// Minimal view of the engine's [`App`] needed by [`AvatarSlots`] (implemented by [`App`]
/// in production and by a lightweight mock in native unit tests without DOM or backend).
pub trait AvatarHost {
    fn avatar_placements(&self) -> &[AvatarPlacement];
    fn avatar_rgba(&self, id: u64) -> Option<(u32, u32, &[u8])>;
    fn on_browser_avatar_failed(&mut self, id: u64);
    fn on_browser_avatar_succeeded(&mut self, id: u64);
}

impl AvatarHost for App {
    fn avatar_placements(&self) -> &[AvatarPlacement] {
        App::avatar_placements(self)
    }

    fn avatar_rgba(&self, id: u64) -> Option<(u32, u32, &[u8])> {
        App::avatar_rgba(self, id)
    }

    fn on_browser_avatar_failed(&mut self, id: u64) {
        App::on_browser_avatar_failed(self, id);
    }

    fn on_browser_avatar_succeeded(&mut self, id: u64) {
        App::on_browser_avatar_succeeded(self, id);
    }
}

/// Operations on concrete avatar slots (DOM `<canvas>` elements on wasm; fake slots in
/// native unit tests).
pub trait SlotOps<S> {
    fn geometry(slot: &S) -> SlotGeometry;
    fn backing(slot: &S) -> (u32, u32);
    fn apply_geometry(&mut self, slot: &mut S, geom: SlotGeometry);
    fn create<H: AvatarHost>(
        &mut self,
        host: &H,
        key: CanvasKey,
        geom: SlotGeometry,
        scale: BackingScale,
    ) -> Option<S>;
    fn repaint<H: AvatarHost>(
        &mut self,
        slot: &mut S,
        host: &H,
        key: CanvasKey,
        geom: SlotGeometry,
        scale: BackingScale,
    ) -> bool;
    fn destroy(&mut self, slot: S);
}

/// Whether a slot's current backing dimensions differ from the desired backing dimensions
/// for `(key, geom, scale)`.
pub fn needs_repaint<H: AvatarHost>(
    host: &H,
    key: CanvasKey,
    geom: SlotGeometry,
    current: (u32, u32),
    scale: BackingScale,
) -> bool {
    let Some((img_w, img_h, _)) = host.avatar_rgba(key.avatar_id) else {
        return false;
    };
    let Some((_src_y, slice_h, _, _)) =
        pixel_slice(img_w, img_h, key.skip, key.area_rows, key.total_rows)
    else {
        return false;
    };
    backing_size(img_w, slice_h, geom.w, geom.h, scale).is_some_and(|desired| desired != current)
}

/// Pure DOM-free slot bookkeeping shared between the browser's `AvatarLayer` and native
/// unit tests: tracks active slots, reconciles placement diffs, destroys every slot of a
/// failed `avatar_id` before updating `last_placements`, and notifies [`AvatarHost`] of
/// failed and succeeded avatar ids.
pub struct AvatarSlots<S> {
    last_placements: Vec<AvatarPlacement>,
    last_scale: Option<BackingScale>,
    slots: HashMap<CanvasKey, S>,
}

impl<S> Default for AvatarSlots<S> {
    fn default() -> Self {
        Self {
            last_placements: Vec::new(),
            last_scale: None,
            slots: HashMap::new(),
        }
    }
}

impl<S> AvatarSlots<S> {
    pub fn clear<O: SlotOps<S>>(&mut self, ops: &mut O) {
        for (_, slot) in self.slots.drain() {
            ops.destroy(slot);
        }
        self.last_placements.clear();
        self.last_scale = None;
    }

    /// Whether `dpr` differs from the backing scale last synced while at least one avatar
    /// slot is active (used to detect DPR-only changes such as monitor moves or zoom).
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
    fn contains_avatar(&self, avatar_id: u64) -> bool {
        self.slots.keys().any(|k| k.avatar_id == avatar_id)
    }

    fn destroy_failed_slots<O: SlotOps<S>>(&mut self, failed: &[u64], ops: &mut O) {
        if failed.is_empty() {
            return;
        }
        let doomed: Vec<CanvasKey> = self
            .slots
            .keys()
            .copied()
            .filter(|k| failed.contains(&k.avatar_id))
            .collect();
        for key in doomed {
            if let Some(slot) = self.slots.remove(&key) {
                ops.destroy(slot);
            }
        }
    }

    /// Reconciles `host.avatar_placements()` into `self.slots` and reports any failed or
    /// succeeded avatar ids back to `host`.
    pub fn sync_with_host<H: AvatarHost, O: SlotOps<S>>(
        &mut self,
        host: &mut H,
        cell_size: (f32, f32),
        dpr: f64,
        ops: &mut O,
    ) -> Vec<u64> {
        let (changed, failed) = self.sync(host, cell_size, dpr, ops);
        if changed {
            for &id in &failed {
                host.on_browser_avatar_failed(id);
            }
            for placement in &self.last_placements {
                host.on_browser_avatar_succeeded(placement.id);
            }
        }
        failed
    }

    /// Reconciles `host.avatar_placements()` against `self.slots`. Returns `(changed, failed_ids)`.
    fn sync<H: AvatarHost, O: SlotOps<S>>(
        &mut self,
        host: &H,
        cell_size: (f32, f32),
        dpr: f64,
        ops: &mut O,
    ) -> (bool, Vec<u64>) {
        let placements = host.avatar_placements();
        let scale = BackingScale::new(cell_size.0, cell_size.1, dpr);
        let scale_changed = self.last_scale != Some(scale);
        let placements_same = self.last_placements == placements;
        if placements_same && !scale_changed {
            return (false, Vec::new());
        }

        let mut failed: Vec<u64> = Vec::new();
        let record_failed = |failed: &mut Vec<u64>, id: u64| {
            if !failed.contains(&id) {
                failed.push(id);
            }
        };

        if placements_same {
            // Only cell metrics or DPR changed: re-render any slot whose target backing
            // pixel size actually changed, keeping existing DOM nodes in place.
            let keys: Vec<CanvasKey> = self.slots.keys().copied().collect();
            for key in keys {
                if failed.contains(&key.avatar_id) {
                    continue;
                }
                let (geom, backing) = {
                    let Some(slot) = self.slots.get(&key) else {
                        continue;
                    };
                    (O::geometry(slot), O::backing(slot))
                };
                if !needs_repaint(host, key, geom, backing, scale) {
                    continue;
                }
                let repainted = self
                    .slots
                    .get_mut(&key)
                    .is_some_and(|slot| ops.repaint(slot, host, key, geom, scale));
                if !repainted {
                    record_failed(&mut failed, key.avatar_id);
                }
            }
            // Destroy EVERY slot belonging to any failed avatar id before trimming
            // `last_placements` so working sibling occurrences never leak over restored
            // tiles or future modals during cooldown.
            self.destroy_failed_slots(&failed, ops);
            self.last_scale = Some(scale);
            if !failed.is_empty() {
                self.last_placements = placed_without_failed(placements, &failed);
            }
            return (true, failed);
        }

        let active: HashSet<CanvasKey> = self.slots.keys().copied().collect();
        let Some(diff) = diff_placements(&self.last_placements, &active, placements) else {
            self.last_scale = Some(scale);
            return (true, Vec::new());
        };

        for key in diff.remove {
            if let Some(slot) = self.slots.remove(&key) {
                ops.destroy(slot);
            }
        }
        for (key, geom) in diff.update {
            if failed.contains(&key.avatar_id) {
                continue;
            }
            let needs_size_check = self.slots.get(&key).is_some_and(|slot| {
                let prev = O::geometry(slot);
                scale_changed || prev.w != geom.w || prev.h != geom.h
            });
            if let Some(slot) = self.slots.get_mut(&key) {
                ops.apply_geometry(slot, geom);
            }
            if needs_size_check {
                let want_repaint = self
                    .slots
                    .get(&key)
                    .is_some_and(|slot| needs_repaint(host, key, geom, O::backing(slot), scale));
                if want_repaint {
                    let repainted = self
                        .slots
                        .get_mut(&key)
                        .is_some_and(|slot| ops.repaint(slot, host, key, geom, scale));
                    if !repainted {
                        record_failed(&mut failed, key.avatar_id);
                    }
                }
            }
        }
        for (key, geom) in diff.create {
            if failed.contains(&key.avatar_id) {
                continue;
            }
            if let Some(slot) = ops.create(host, key, geom, scale) {
                self.slots.insert(key, slot);
            } else {
                record_failed(&mut failed, key.avatar_id);
            }
        }

        // Destroy EVERY slot belonging to any failed avatar id before updating
        // `last_placements` so sibling occurrences cannot linger when the engine suppresses
        // that picture on subsequent frames.
        self.destroy_failed_slots(&failed, ops);
        self.last_scale = Some(scale);
        self.last_placements = placed_without_failed(placements, &failed);
        (true, failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`scale_cover`], owned, to compare.
    fn scaled(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Option<Vec<u8>> {
        scale_cover(src, src_w, src_h, dst_w, dst_h).map(Cow::into_owned)
    }

    fn placement(id: u64, x: u16, y: u16, kind: AvatarKind) -> AvatarPlacement {
        AvatarPlacement {
            id,
            x,
            y,
            width: 2,
            height: 1,
            skip: 0,
            total_rows: 1,
            kind,
        }
    }

    #[test]
    fn steady_frame_produces_no_diff() {
        let frame = vec![
            placement(1, 2, 3, AvatarKind::Room),
            placement(2, 2, 4, AvatarKind::User),
        ];
        let active: HashSet<_> = keyed_slots(&frame).into_iter().map(|(k, _)| k).collect();
        assert_eq!(diff_placements(&frame, &active, &frame), None);
    }

    #[test]
    fn scroll_reuses_visible_canvases_and_swaps_only_edges() {
        let before = vec![
            placement(10, 2, 3, AvatarKind::Room),
            placement(11, 2, 4, AvatarKind::User),
            placement(12, 2, 5, AvatarKind::Room),
        ];
        let active: HashSet<_> = keyed_slots(&before).into_iter().map(|(k, _)| k).collect();
        // Scroll down 1 row: id 10 leaves, 11 & 12 move up by 1, 13 enters.
        let after = vec![
            placement(11, 2, 3, AvatarKind::User),
            placement(12, 2, 4, AvatarKind::Room),
            placement(13, 2, 5, AvatarKind::User),
        ];
        let diff = diff_placements(&before, &active, &after).expect("scroll changes placements");
        assert_eq!(diff.remove.len(), 1);
        assert_eq!(diff.remove[0].avatar_id, 10);
        assert_eq!(diff.create.len(), 1);
        assert_eq!(diff.create[0].0.avatar_id, 13);
        assert_eq!(diff.create[0].1.y, 5);
        assert_eq!(diff.update.len(), 2);
        assert_eq!(diff.update[0].0.avatar_id, 11);
        assert_eq!(diff.update[0].1.y, 3);
        assert_eq!(diff.update[1].0.avatar_id, 12);
        assert_eq!(diff.update[1].1.y, 4);
    }

    #[test]
    fn duplicate_avatar_in_same_frame_gets_distinct_keys() {
        let frame = vec![
            placement(7, 2, 3, AvatarKind::User),
            placement(7, 40, 20, AvatarKind::User),
        ];
        let slots = keyed_slots(&frame);
        assert_eq!(slots.len(), 2);
        assert_ne!(slots[0].0, slots[1].0);
        assert_eq!(slots[0].0.occurrence, 0);
        assert_eq!(slots[1].0.occurrence, 1);
    }

    #[test]
    fn modal_clears_all_placements_and_closing_restores() {
        let base = vec![
            placement(1, 2, 3, AvatarKind::Room),
            placement(2, 2, 4, AvatarKind::User),
        ];
        let active: HashSet<_> = keyed_slots(&base).into_iter().map(|(k, _)| k).collect();
        let hide = diff_placements(&base, &active, &[]).unwrap();
        assert_eq!(hide.remove.len(), 2);
        assert!(hide.create.is_empty());
        assert!(hide.update.is_empty());

        let show = diff_placements(&[], &HashSet::new(), &base).unwrap();
        assert!(show.remove.is_empty());
        assert_eq!(show.create.len(), 2);
    }

    #[test]
    fn evicted_and_reloaded_avatar_with_new_id_replaces_canvas() {
        let before = vec![placement(5, 2, 3, AvatarKind::Room)];
        let active: HashSet<_> = keyed_slots(&before).into_iter().map(|(k, _)| k).collect();
        let after = vec![placement(99, 2, 3, AvatarKind::Room)];
        let diff = diff_placements(&before, &active, &after).unwrap();
        assert_eq!(diff.remove.len(), 1);
        assert_eq!(diff.remove[0].avatar_id, 5);
        assert_eq!(diff.create.len(), 1);
        assert_eq!(diff.create[0].0.avatar_id, 99);
        assert!(diff.update.is_empty());
    }

    #[test]
    fn pixel_slice_and_clip_edges_match_two_line_previews() {
        // Full 96x96 avatar.
        assert_eq!(pixel_slice(96, 96, 0, 1, 1), Some((0, 96, 0, 96 * 96 * 4)));
        assert_eq!(pixel_slice(96, 96, 0, 2, 2), Some((0, 96, 0, 96 * 96 * 4)));
        assert_eq!(clip_edge(0, 2, 2), ClipEdge::None);
        assert_eq!(clip_edge(0, 2, 2).class_name(), None);

        // Top half of a 2-row avatar (bottom edge scrolled off screen).
        assert_eq!(pixel_slice(96, 96, 0, 1, 2), Some((0, 48, 0, 96 * 48 * 4)));
        assert_eq!(clip_edge(0, 1, 2), ClipEdge::Bottom);
        assert_eq!(
            clip_edge(0, 1, 2).class_name(),
            Some("mr-avatar-clip-bottom")
        );

        // Bottom half of a 2-row avatar (top row scrolled off screen).
        assert_eq!(
            pixel_slice(96, 96, 1, 1, 2),
            Some((48, 48, 96 * 48 * 4, 96 * 96 * 4))
        );
        assert_eq!(clip_edge(1, 1, 2), ClipEdge::Top);
        assert_eq!(clip_edge(1, 1, 2).class_name(), Some("mr-avatar-clip-top"));

        // Edge cases never panic or slice out of bounds.
        assert_eq!(pixel_slice(0, 96, 0, 1, 1), None);
        assert_eq!(pixel_slice(96, 0, 0, 1, 1), None);
        assert_eq!(pixel_slice(96, 96, 0, 0, 1), None);
        assert_eq!(pixel_slice(1, 1, 1, 1, 2), Some((0, 1, 0, 4)));
        assert_eq!(clip_edge(1, 1, 3), ClipEdge::Both);
        assert_eq!(clip_edge(1, 1, 3).class_name(), Some("mr-avatar-clip-both"));
    }

    #[test]
    fn kind_classes_distinguish_users_and_rooms() {
        assert_eq!(kind_class(AvatarKind::User), "mr-avatar-user");
        assert_eq!(kind_class(AvatarKind::Room), "mr-avatar-room");
    }

    #[test]
    fn backing_size_matches_device_pixels_capped_at_source() {
        // Typical DejaVu Sans Mono 15px cell size: ~9.03 × 18.0 CSS px.
        let s1 = BackingScale::new(9.03, 18.0, 1.0);
        let s2 = BackingScale::new(9.03, 18.0, 2.0);
        let s3 = BackingScale::new(9.03, 18.0, 3.0);

        // 2×1 tile from 96×96 source: shrinks to tile device pixels at 1×, 2×, 3×.
        assert_eq!(backing_size(96, 96, 2, 1, s1), Some((18, 18)));
        assert_eq!(backing_size(96, 96, 2, 1, s2), Some((36, 36)));
        assert_eq!(backing_size(96, 96, 2, 1, s3), Some((54, 54)));

        // 4×2 tile from 96×96 source: 36×36 at 1×, 72×72 at 2×, capped at 96×96 at 3× (108 > 96).
        assert_eq!(backing_size(96, 96, 4, 2, s1), Some((36, 36)));
        assert_eq!(backing_size(96, 96, 4, 2, s2), Some((72, 72)));
        assert_eq!(backing_size(96, 96, 4, 2, s3), Some((96, 96)));

        // Clipped 4×1 half from 96×48 slice: 36×18 at 1×, 72×36 at 2×, capped at 96×48 at 3×.
        assert_eq!(backing_size(96, 48, 4, 1, s1), Some((36, 18)));
        assert_eq!(backing_size(96, 48, 4, 1, s2), Some((72, 36)));
        assert_eq!(backing_size(96, 48, 4, 1, s3), Some((96, 48)));

        // One-axis-over-cap tiles scale both axes by ONE factor so aspect ratio is kept
        // (no double crop between `cover_crop` and CSS `object-fit: cover`).
        // 6×2 at 2× with 10×20 cells = 120×80 (3:2) into 96×96 -> capped by 96/120 = 0.8 -> 96×64.
        let rect_scale = BackingScale::new(10.0, 20.0, 2.0);
        assert_eq!(backing_size(96, 96, 6, 2, rect_scale), Some((96, 64)));
        // Tall 4×3 at 2× with 10×20 cells = 80×120 (2:3) into 96×96 -> capped by 96/120 = 0.8 -> 64×96.
        assert_eq!(backing_size(96, 96, 4, 3, rect_scale), Some((64, 96)));

        // Zero / non-finite edge cases fall back safely without panicking.
        assert_eq!(backing_size(0, 96, 2, 1, s1), None);
        assert_eq!(
            backing_size(96, 96, 2, 1, BackingScale::new(0.0, 0.0, 2.0)),
            Some((96, 96))
        );
        assert_eq!(
            backing_size(96, 96, 2, 1, BackingScale::new(9.03, 18.0, f64::NAN)),
            Some((18, 18))
        );
    }

    #[test]
    fn cover_crop_preserves_aspect_ratio() {
        assert_eq!(cover_crop(96, 96, 36, 36), (0.0, 0.0, 96.0, 96.0));
        // Wide source (96×48) into square dst (36×36): trims left & right equally.
        let (sx, sy, sw, sh) = cover_crop(96, 48, 36, 36);
        assert_eq!((sx, sy, sw, sh), (24.0, 0.0, 48.0, 48.0));
        // Tall source (48×96) into square dst (36×36): trims top & bottom equally.
        let (sx, sy, sw, sh) = cover_crop(48, 96, 36, 36);
        assert_eq!((sx, sy, sw, sh), (0.0, 24.0, 48.0, 48.0));
    }

    fn solid(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        px.repeat((w * h) as usize)
    }

    #[test]
    fn scale_cover_keeps_a_source_of_the_same_size() {
        let src: Vec<u8> = (0..2 * 2 * 4).map(|v| v as u8 * 9).collect();
        // Not even copied.
        assert!(matches!(
            scale_cover(&src, 2, 2, 2, 2),
            Some(Cow::Borrowed(_))
        ));
        assert_eq!(scaled(&src, 2, 2, 2, 2), Some(src));
    }

    #[test]
    fn scale_cover_averages_the_area_of_each_pixel() {
        let src = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 255, 255],
        ]
        .concat();
        assert_eq!(scaled(&src, 2, 2, 1, 1), Some(vec![128, 128, 128, 255]));
        // A uniform picture stays uniform at an uneven ratio (96 -> 40, as on a phone).
        let src = solid(96, 96, [10, 200, 30, 255]);
        let out = scaled(&src, 96, 96, 40, 40).unwrap();
        assert_eq!(out, solid(40, 40, [10, 200, 30, 255]));
    }

    #[test]
    fn scale_cover_weights_colour_by_alpha() {
        // Opaque red beside fully transparent black: half-transparent red, not dark red.
        let src = [[255, 0, 0, 255], [0, 0, 0, 0]].concat();
        assert_eq!(scaled(&src, 2, 1, 1, 1), Some(vec![255, 0, 0, 128]));
        let clear = solid(4, 4, [0, 0, 0, 0]);
        assert_eq!(scaled(&clear, 4, 4, 2, 2), Some(solid(2, 2, [0, 0, 0, 0])));
    }

    #[test]
    fn scale_cover_crops_like_cover() {
        // A wide 4×2 picture into a square: only the middle two columns show.
        let black = [0, 0, 0, 255];
        let white = [255, 255, 255, 255];
        let src = [black, white, white, black, black, white, white, black].concat();
        assert_eq!(scaled(&src, 4, 2, 1, 1), Some(white.to_vec()));
        assert_eq!(scaled(&src, 4, 2, 2, 2), Some(solid(2, 2, white)));
    }

    #[test]
    fn scale_cover_refuses_empty_sizes_and_short_buffers() {
        let src = solid(2, 2, [1, 2, 3, 255]);
        assert_eq!(scaled(&src, 0, 2, 1, 1), None);
        assert_eq!(scaled(&src, 2, 2, 0, 1), None);
        assert_eq!(scaled(&src[..15], 2, 2, 1, 1), None);
    }

    #[test]
    fn area_weights_cover_each_pixel_once() {
        for (start, len, src_len, dst_len) in [
            (0.0, 96.0, 96, 40),
            (24.0, 48.0, 96, 36),
            (0.0, 37.0, 37, 11),
            (0.5, 3.0, 4, 3),
        ] {
            let weights = area_weights(start, len, src_len, dst_len);
            assert_eq!(weights.len(), dst_len);
            for parts in &weights {
                let total: f64 = parts.iter().map(|&(_, w)| w).sum();
                assert!(
                    (total - 1.0).abs() < 1e-9,
                    "{start} {len} {dst_len}: {total}"
                );
                assert!(parts.iter().all(|&(j, w)| j < src_len && w > 0.0));
            }
        }
    }

    #[test]
    fn failed_canvas_creation_is_excluded_from_placed_and_retried() {
        let wanted = vec![
            placement(1, 2, 3, AvatarKind::Room),
            placement(2, 2, 4, AvatarKind::User),
        ];
        // Suppose id 2 failed canvas creation: only id 1 is recorded as placed.
        let placed = placed_without_failed(&wanted, &[2]);
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].id, 1);
        let active: HashSet<_> = keyed_slots(&placed).into_iter().map(|(k, _)| k).collect();

        // While engine suppresses id 2 during cooldown, placements == [1] -> no DOM work.
        assert_eq!(diff_placements(&placed, &active, &placed), None);

        // After cooldown elapses, engine places [1, 2] again -> id 2 is created cleanly.
        let retry = diff_placements(&placed, &active, &wanted).expect("retry triggers create");
        assert!(retry.remove.is_empty());
        assert_eq!(retry.create.len(), 1);
        assert_eq!(retry.create[0].0.avatar_id, 2);
    }

    #[derive(Debug, Clone)]
    struct FakeSlot {
        key: CanvasKey,
        geom: SlotGeometry,
        backing: (u32, u32),
    }

    #[derive(Default)]
    struct FakeOps {
        fail_create: HashSet<(u64, u16)>,
        fail_repaint: HashSet<(u64, u16)>,
        destroyed: Vec<CanvasKey>,
    }

    impl SlotOps<FakeSlot> for FakeOps {
        fn geometry(slot: &FakeSlot) -> SlotGeometry {
            slot.geom
        }

        fn backing(slot: &FakeSlot) -> (u32, u32) {
            slot.backing
        }

        fn apply_geometry(&mut self, slot: &mut FakeSlot, geom: SlotGeometry) {
            slot.geom = geom;
        }

        fn create<H: AvatarHost>(
            &mut self,
            host: &H,
            key: CanvasKey,
            geom: SlotGeometry,
            scale: BackingScale,
        ) -> Option<FakeSlot> {
            if self.fail_create.contains(&(key.avatar_id, key.occurrence)) {
                return None;
            }
            let (img_w, img_h, _) = host.avatar_rgba(key.avatar_id)?;
            let (_, slice_h, _, _) =
                pixel_slice(img_w, img_h, key.skip, key.area_rows, key.total_rows)?;
            let backing = backing_size(img_w, slice_h, geom.w, geom.h, scale)?;
            Some(FakeSlot { key, geom, backing })
        }

        fn repaint<H: AvatarHost>(
            &mut self,
            slot: &mut FakeSlot,
            host: &H,
            key: CanvasKey,
            geom: SlotGeometry,
            scale: BackingScale,
        ) -> bool {
            if self.fail_repaint.contains(&(key.avatar_id, key.occurrence)) {
                return false;
            }
            let Some((img_w, img_h, _)) = host.avatar_rgba(key.avatar_id) else {
                return false;
            };
            let Some((_, slice_h, _, _)) =
                pixel_slice(img_w, img_h, key.skip, key.area_rows, key.total_rows)
            else {
                return false;
            };
            let Some(backing) = backing_size(img_w, slice_h, geom.w, geom.h, scale) else {
                return false;
            };
            slot.backing = backing;
            true
        }

        fn destroy(&mut self, slot: FakeSlot) {
            self.destroyed.push(slot.key);
        }
    }

    struct MockHost {
        placements: Vec<AvatarPlacement>,
        rgba: Vec<u8>,
        failed: Vec<u64>,
        succeeded: Vec<u64>,
    }

    impl MockHost {
        fn new(placements: Vec<AvatarPlacement>) -> Self {
            Self {
                placements,
                rgba: vec![255; 96 * 96 * 4],
                failed: Vec::new(),
                succeeded: Vec::new(),
            }
        }
    }

    impl AvatarHost for MockHost {
        fn avatar_placements(&self) -> &[AvatarPlacement] {
            &self.placements
        }

        fn avatar_rgba(&self, _id: u64) -> Option<(u32, u32, &[u8])> {
            Some((96, 96, &self.rgba))
        }

        fn on_browser_avatar_failed(&mut self, id: u64) {
            self.failed.push(id);
            self.placements.retain(|p| p.id != id);
        }

        fn on_browser_avatar_succeeded(&mut self, id: u64) {
            self.succeeded.push(id);
        }
    }

    #[test]
    fn failed_occurrence_destroys_sibling_slots_and_notifies_host() {
        let id_x = 10;
        let id_y = 20;
        let mut host = MockHost::new(vec![
            placement(id_x, 2, 3, AvatarKind::Room),
            placement(id_x, 2, 5, AvatarKind::Room),
            placement(id_y, 2, 7, AvatarKind::User),
        ]);

        // Create fails on occurrence 1 of X while occurrence 0 succeeded: occurrence 0 MUST
        // also be destroyed before updating `last_placements`, leaving only Y active.
        let mut state: AvatarSlots<FakeSlot> = AvatarSlots::default();
        let mut ops = FakeOps::default();
        ops.fail_create.insert((id_x, 1));
        let failed = state.sync_with_host(&mut host, (9.03, 18.0), 2.0, &mut ops);
        assert_eq!(failed, vec![id_x]);
        assert_eq!(host.failed, vec![id_x]);
        assert_eq!(host.succeeded, vec![id_y]);
        assert!(!state.contains_avatar(id_x));
        assert!(state.contains_avatar(id_y));
        assert_eq!(state.len(), 1);
        assert!(
            ops.destroyed
                .iter()
                .any(|k| k.avatar_id == id_x && k.occurrence == 0),
            "working sibling slot (X, occ 0) must be destroyed on failure"
        );

        // Next frame during cooldown: host emits only Y -> matches `last_placements`, zero
        // X slots exist. Opening a modal (`[]`) removes Y cleanly -> 0 slots remain.
        let failed2 = state.sync_with_host(&mut host, (9.03, 18.0), 2.0, &mut ops);
        assert!(failed2.is_empty());
        assert!(!state.contains_avatar(id_x));

        host.placements.clear();
        state.sync_with_host(&mut host, (9.03, 18.0), 2.0, &mut ops);
        assert_eq!(state.len(), 0);
    }

    #[test]
    fn repaint_failure_on_dpr_change_destroys_sibling_slots_when_only_picture() {
        let id_x = 42;
        let mut host = MockHost::new(vec![
            placement(id_x, 2, 3, AvatarKind::Room),
            placement(id_x, 2, 5, AvatarKind::Room),
        ]);

        // Frame 1 at 2× DPR: both occurrences of X succeed.
        let mut state: AvatarSlots<FakeSlot> = AvatarSlots::default();
        assert!(!state.dpr_changed(1.0));
        let mut ops = FakeOps::default();
        let failed = state.sync_with_host(&mut host, (9.03, 18.0), 2.0, &mut ops);
        assert!(failed.is_empty());
        assert_eq!(state.len(), 2);
        assert_eq!(host.succeeded, vec![id_x, id_x]);
        assert!(!state.dpr_changed(2.0));
        assert!(state.dpr_changed(1.0));
        assert!(state.dpr_changed(3.0));

        // Frame 2: DPR-only change (2× -> 1×, identical placements), repaint fails for
        // occurrence 1 -> BOTH occurrences of X are destroyed immediately (`state.len() == 0`),
        // so opening a modal during cooldown leaves zero canvases above it.
        ops.fail_repaint.insert((id_x, 1));
        let failed = state.sync_with_host(&mut host, (9.03, 18.0), 1.0, &mut ops);
        assert_eq!(failed, vec![id_x]);
        assert_eq!(host.failed, vec![id_x]);
        assert_eq!(state.len(), 0);
        assert!(
            ops.destroyed
                .iter()
                .any(|k| k.avatar_id == id_x && k.occurrence == 0)
        );
        assert!(
            ops.destroyed
                .iter()
                .any(|k| k.avatar_id == id_x && k.occurrence == 1)
        );
        assert!(host.placements.is_empty());

        // Frame 3: retry succeeds when X returns -> both slots recreated and success reported.
        ops.fail_repaint.clear();
        host.succeeded.clear();
        host.placements = vec![
            placement(id_x, 2, 3, AvatarKind::Room),
            placement(id_x, 2, 5, AvatarKind::Room),
        ];
        let failed3 = state.sync_with_host(&mut host, (9.03, 18.0), 1.0, &mut ops);
        assert!(failed3.is_empty());
        assert_eq!(state.len(), 2);
        assert_eq!(host.succeeded, vec![id_x, id_x]);
    }

    #[test]
    fn real_app_host_marks_dirty_when_failed_id_is_reported() {
        use matrix_rat_engine::engine::{ColorScheme, Config, NothingHere, Platform};

        let storage = Box::new(crate::storage::BrowserStorage::new(
            crate::storage::MemoryStore::default(),
        ));
        let mut app = App::new_in_scheme(
            &Config::default(),
            storage,
            Box::new(NothingHere),
            None,
            ColorScheme::Dark,
        );
        app.set_platform(Platform::Browser);
        let _ = app.take_dirty();

        // Real `AvatarHost` impl on `App` marks the app dirty on failure and runs cleanly
        // through `AvatarSlots::sync_with_host`.
        app.on_browser_avatar_failed(7);
        assert!(app.take_dirty());
        let mut state: AvatarSlots<FakeSlot> = AvatarSlots::default();
        let mut ops = FakeOps::default();
        assert!(
            state
                .sync_with_host(&mut app, (9.03, 18.0), 2.0, &mut ops)
                .is_empty()
        );
    }

    #[test]
    fn dpr_watch_state_rearms_after_consumed_even_on_a_b_a_transition() {
        let mut watch = DprWatchState::default();
        assert!(watch.needs_arm(2.0));
        watch.mark_armed(2.0);
        // Same DPR while listener is still live: no need to re-arm.
        assert!(!watch.needs_arm(2.0));
        // Different DPR (e.g. tick fallback): must re-arm.
        assert!(watch.needs_arm(1.0));

        // Once the one-shot `change` event fires, DPR might bounce 2.0 -> 1.0 -> 2.0 before
        // the callback runs: `needs_arm(2.0)` MUST still return true because the one-shot
        // listener has been consumed.
        watch.on_fired();
        assert!(watch.needs_arm(2.0));
        watch.mark_armed(2.0);
        assert!(!watch.needs_arm(2.0));

        // Clearing resets to unarmed.
        watch.clear();
        assert!(watch.needs_arm(2.0));
    }
}
