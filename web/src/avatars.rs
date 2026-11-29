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
}
