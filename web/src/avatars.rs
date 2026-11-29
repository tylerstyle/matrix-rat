//! Pure keyed-reconciliation and geometry rules for the browser's avatar `<canvas>` layer
//! (built and unit-tested natively in `cargo test --workspace`; DOM wiring lives in
//! `avatars_dom`).

use std::collections::{HashMap, HashSet};

use matrix_rat_engine::engine::{AvatarKind, AvatarPlacement};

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

/// Backing-store dimensions `(dst_w, dst_h)` for a canvas covering `tile_cols × tile_rows`
/// grid cells at `scale`, capped at the source pixel slice `(src_w, src_h)`.
///
/// Below source size (e.g. a 2×1 tile at 1× DPR ≈ 18×18 px from a 96×96 avatar), the
/// canvas is sized to the tile's device pixels and downscaled once with high smoothing.
/// At or above source size (e.g. a 4×2 tile at 3× DPR ≈ 108×108 px from 96×96), the
/// canvas stays at the source dimensions and the browser scales it.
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
    let dev_w = (f64::from(tile_cols) * cw * dpr).round().max(1.0) as u32;
    let dev_h = (f64::from(tile_rows) * ch * dpr).round().max(1.0) as u32;
    Some((dev_w.min(src_w), dev_h.min(src_h)))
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
