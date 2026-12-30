//! Pure keyed-reconciliation and aspect-preserving band geometry for the browser's
//! message and viewer `<canvas>` picture layer (built and unit-tested natively in
//! `cargo test --workspace`; DOM wiring lives in `pictures_dom`).
//!
//! The canvases of a frame, and which of them are kept for the next, are here.
//!
//! | File | What is in it |
//! |---|---|
//! | `scale.rs` | how many pixels a cell takes, and when that changed |
//! | `bands.rs` | which part of a picture is painted, and where |
//! | `badges.rs` | the marks on pictures that play or move |

mod badges;
mod bands;
mod scale;

use std::collections::{HashMap, HashSet};

use matrix_rat_engine::engine::{App, PictureKind, PicturePlacement};

use crate::slots;

pub use badges::{
    GifBadge, PlayBadge, gif_badge_rect, gif_badge_visible, play_badge, play_mark_visible,
};
pub use bands::{PictureBandRects, ViewerTransform, picture_band_rects, viewer_zoomed_rects};
pub use scale::{BackingScale, DprWatchState};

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
