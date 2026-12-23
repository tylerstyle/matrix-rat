//! Pure keyed-reconciliation, CSS clip-edge geometry, and bounded `blob:` URL cache
//! bookkeeping for the browser's `<img>` avatar layer (built and unit-tested natively in
//! `cargo test --workspace`; DOM wiring lives in `avatars_dom`).

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use matrix_rat_engine::engine::{App, AvatarKind, AvatarPlacement, BackdropRect};

/// Pure clip-path memoization key for `#avatars`'s `--mr-avatars-clip` custom property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvatarsClipKey {
    cutouts: Vec<BackdropRect>,
    cell_w_bits: u32,
    cell_h_bits: u32,
    outer_w_bits: u64,
    outer_h_bits: u64,
}

impl AvatarsClipKey {
    pub fn new(cutouts: &[BackdropRect], cell_size: (f32, f32), outer_px: (f64, f64)) -> Self {
        Self {
            cutouts: cutouts.to_vec(),
            cell_w_bits: cell_size.0.to_bits(),
            cell_h_bits: cell_size.1.to_bits(),
            outer_w_bits: outer_px.0.to_bits(),
            outer_h_bits: outer_px.1.to_bits(),
        }
    }
}

/// Computes the outer pixel box covering both the logical cell grid and the viewport
/// (`#avatars` and `#term` share `#term-wrap`, filled within `viewport_px`), plus 2 px
/// of slack so sub-cell edges on the right/bottom are never clipped.
pub fn avatars_clip_outer_px(
    screen: (u16, u16),
    cell_size: (f32, f32),
    viewport_px: (f64, f64),
) -> (f64, f64) {
    let cw = f64::from(cell_size.0);
    let ch = f64::from(cell_size.1);
    let outer_w = (f64::from(screen.0) * cw).max(viewport_px.0.max(0.0)) + 2.0;
    let outer_h = (f64::from(screen.1) * ch).max(viewport_px.1.max(0.0)) + 2.0;
    (outer_w, outer_h)
}

/// Formats a CSP-clean CSS `clip-path: path(evenodd, ...)` value punching exact cell
/// cutouts out of `#avatars`.
///
/// Returns `None` when `cutouts` has no non-empty rectangles or when `cell_size` /
/// `outer_px` is non-finite or non-positive. Callers must pass strictly disjoint
/// rectangles (as produced by `add_overlay_cutout` in the engine) so `evenodd` never
/// cancels overlapping subpaths into an unclipped island.
pub fn format_avatars_clip_path(
    cutouts: &[BackdropRect],
    cell_size: (f32, f32),
    outer_px: (f64, f64),
) -> Option<String> {
    let (cell_w, cell_h) = (f64::from(cell_size.0), f64::from(cell_size.1));
    let (outer_w, outer_h) = outer_px;
    if cutouts.is_empty()
        || !cell_w.is_finite()
        || !cell_h.is_finite()
        || cell_w <= 0.0
        || cell_h <= 0.0
        || !outer_w.is_finite()
        || !outer_h.is_finite()
        || outer_w <= 0.0
        || outer_h <= 0.0
    {
        return None;
    }
    use std::fmt::Write as _;
    let mut out = String::new();
    let mut count = 0usize;
    for r in cutouts {
        if r.width == 0 || r.height == 0 {
            continue;
        }
        if count == 0 {
            let _ = write!(out, "path(evenodd, \"M0 0 H{outer_w:.2} V{outer_h:.2} H0 Z");
        }
        let x0 = f64::from(r.x) * cell_w;
        let y0 = f64::from(r.y) * cell_h;
        let x1 = f64::from(r.x.saturating_add(r.width)) * cell_w;
        let y1 = f64::from(r.y.saturating_add(r.height)) * cell_h;
        let _ = write!(out, " M{x0:.2} {y0:.2} H{x1:.2} V{y1:.2} H{x0:.2} Z");
        count += 1;
    }
    if count == 0 {
        return None;
    }
    out.push_str("\")");
    Some(out)
}

/// Steady-frame memoization state for `#avatars`'s `--mr-avatars-clip` custom property.
#[derive(Default)]
pub struct AvatarsClipCache {
    last: Option<AvatarsClipKey>,
}

impl AvatarsClipCache {
    /// Returns the DOM action needed for `--mr-avatars-clip`:
    /// - `None`: unchanged (zero DOM writes on steady frames)
    /// - `Some(None)`: remove `--mr-avatars-clip`
    /// - `Some(Some(css))`: set `--mr-avatars-clip` to `css`
    pub fn update(
        &mut self,
        cutouts: &[BackdropRect],
        cell_size: (f32, f32),
        outer_px: (f64, f64),
    ) -> Option<Option<String>> {
        if cutouts.is_empty() {
            return self.last.take().map(|_| None);
        }
        let key = AvatarsClipKey::new(cutouts, cell_size, outer_px);
        if self.last.as_ref() == Some(&key) {
            return None;
        }
        let value = format_avatars_clip_path(cutouts, cell_size, outer_px);
        if value.is_some() {
            self.last = Some(key);
            Some(value)
        } else {
            self.last.take().map(|_| None)
        }
    }

    /// Clears the cached clip key, returning `true` if a property was active and must be removed.
    pub fn clear(&mut self) -> bool {
        self.last.take().is_some()
    }
}

/// Upper bound on cached off-screen avatar `blob:` object URLs.
///
/// Active on-screen avatars are never evicted while mounted; once they leave the viewport,
/// least-recently-used inactive entries above this cap are revoked immediately.
pub const MAX_CACHED_URLS: usize = 128;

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

/// CSS class for the avatar's shape: circular for users, rounded square for rooms/spaces,
/// and unclipped square for custom emoji.
pub const fn kind_class(kind: AvatarKind) -> &'static str {
    match kind {
        AvatarKind::User => "mr-avatar-user",
        AvatarKind::Room => "mr-avatar-room",
        AvatarKind::Emote => "mr-avatar-emote",
    }
}

/// Stable key for reusing one avatar `<div class="mr-avatar"><img></div>` across frames
/// (such as scrolling a room list).
///
/// Because vertical clipping of 4×2 room previews is applied purely by CSS custom
/// properties on the wrapper and inner `<img>`, scrolling an avatar across the top or
/// bottom edge updates geometry/classes in place without recreating the DOM element.
/// `occurrence` disambiguates multiple placements of the same avatar in one frame (e.g.
/// two rooms sharing one `mxc://` picture).
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct AvatarKey {
    pub avatar_id: u64,
    pub occurrence: u16,
}

/// Grid-cell geometry, vertical clip slice, and shape of one placed avatar slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotGeometry {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub skip: u16,
    pub total_rows: u16,
    pub kind: AvatarKind,
}

impl SlotGeometry {
    pub const fn from_placement(p: AvatarPlacement) -> Self {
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
            kind: p.kind,
        }
    }

    pub const fn clip_edge(self) -> ClipEdge {
        clip_edge(self.skip, self.h, self.total_rows)
    }
}

/// Filters `placements` to those whose ids did not fail slot creation, so failed avatars
/// are never counted as placed in `last_placements`.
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

/// Maps a frame's placements to unique [`AvatarKey`]s and [`SlotGeometry`] values.
pub fn keyed_slots(placements: &[AvatarPlacement]) -> Vec<(AvatarKey, SlotGeometry)> {
    let mut seen: HashMap<u64, u16> = HashMap::with_capacity(placements.len());
    let mut out = Vec::with_capacity(placements.len());
    for &p in placements {
        let count = seen.entry(p.id).or_insert(0);
        let occurrence = *count;
        *count = count.saturating_add(1);
        out.push((
            AvatarKey {
                avatar_id: p.id,
                occurrence,
            },
            SlotGeometry::from_placement(p),
        ));
    }
    out
}

/// Result of reconciling the previous frame's active keys against the current frame's
/// placements.
#[cfg_attr(test, derive(Debug))]
#[derive(Default, PartialEq, Eq)]
pub struct AvatarDiff {
    pub remove: Vec<AvatarKey>,
    pub create: Vec<(AvatarKey, SlotGeometry)>,
    pub update: Vec<(AvatarKey, SlotGeometry)>,
}

/// Computes the minimal DOM changes between `last_placements` (already mirrored in
/// `active_keys`) and `next_placements`.
///
/// Returns `None` when placements are identical to the previous frame so the caller does
/// zero DOM work on steady frames.
pub fn diff_placements(
    last_placements: &[AvatarPlacement],
    active_keys: &HashSet<AvatarKey>,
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
    fn has_avatar(&self, id: u64) -> bool;
    fn avatar_bytes(&self, id: u64) -> Option<(&[u8], &'static str)>;
    fn on_browser_avatar_failed(&mut self, id: u64);
    fn on_browser_avatar_succeeded(&mut self, id: u64);
}

impl AvatarHost for App {
    fn avatar_placements(&self) -> &[AvatarPlacement] {
        App::avatar_placements(self)
    }

    fn has_avatar(&self, id: u64) -> bool {
        App::has_avatar(self, id)
    }

    fn avatar_bytes(&self, id: u64) -> Option<(&[u8], &'static str)> {
        App::avatar_bytes(self, id)
    }

    fn on_browser_avatar_failed(&mut self, id: u64) {
        App::on_browser_avatar_failed(self, id);
    }

    fn on_browser_avatar_succeeded(&mut self, id: u64) {
        App::on_browser_avatar_succeeded(self, id);
    }
}

/// Operations on concrete avatar slots and cached object URLs (DOM `<div><img></div>`
/// elements and `URL.createObjectURL` strings on wasm; fake handles in native unit tests).
pub trait SlotOps<S, U> {
    fn create_url(&mut self, bytes: &[u8], mime: &'static str) -> Option<U>;
    fn revoke_url(&mut self, url: U);
    fn apply_geometry(&mut self, slot: &mut S, geom: SlotGeometry);
    fn create(&mut self, key: AvatarKey, url: &U, geom: SlotGeometry) -> Option<S>;
    fn destroy(&mut self, slot: S);
}

struct CachedUrl<U> {
    url: U,
    last_used: u64,
}

/// Bounded LRU cache of object URLs keyed by avatar id.
///
/// Intentionally does not implement `Debug` so object URLs and avatar ids are never
/// formatted into logs. Every exit path revokes via the supplied `revoke` callback:
/// replacing an entry under the same id, pruning ids evicted from the host store,
/// invalidating a failed id, LRU eviction of inactive entries above `max_entries`, and
/// clearing on logout / stop.
pub struct AvatarUrlCache<U> {
    entries: HashMap<u64, CachedUrl<U>>,
    clock: u64,
    max_entries: usize,
}

impl<U> Default for AvatarUrlCache<U> {
    fn default() -> Self {
        Self::new(MAX_CACHED_URLS)
    }
}

impl<U> AvatarUrlCache<U> {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            max_entries,
        }
    }

    fn next_stamp(&mut self) -> u64 {
        self.clock = self.clock.saturating_add(1);
        self.clock
    }

    pub fn get_touch(&mut self, id: u64) -> Option<&U> {
        let stamp = self.next_stamp();
        let entry = self.entries.get_mut(&id)?;
        entry.last_used = stamp;
        Some(&entry.url)
    }

    pub fn touch(&mut self, id: u64) {
        let stamp = self.next_stamp();
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.last_used = stamp;
        }
    }

    /// Inserts `url` under `id`, revoking any previous URL stored under the same `id`.
    pub fn insert<F: FnMut(U)>(&mut self, id: u64, url: U, mut revoke: F) -> &U {
        let stamp = self.next_stamp();
        let next = CachedUrl {
            url,
            last_used: stamp,
        };
        match self.entries.entry(id) {
            Entry::Occupied(mut occupied) => {
                let prev = occupied.insert(next);
                revoke(prev.url);
                &occupied.into_mut().url
            }
            Entry::Vacant(vacant) => &vacant.insert(next).url,
        }
    }

    /// Removes `id` from the cache, revoking its URL if present.
    pub fn remove<F: FnMut(U)>(&mut self, id: u64, mut revoke: F) -> bool {
        if let Some(prev) = self.entries.remove(&id) {
            revoke(prev.url);
            true
        } else {
            false
        }
    }

    /// Revokes cached entries whose id is neither mounted in `active_ids` nor retained by
    /// the host store (`keep_in_host(id) == false`).
    pub fn prune<P: Fn(u64) -> bool, F: FnMut(U)>(
        &mut self,
        active_ids: &HashSet<u64>,
        keep_in_host: P,
        mut revoke: F,
    ) {
        let doomed: Vec<u64> = self
            .entries
            .keys()
            .copied()
            .filter(|id| !active_ids.contains(id) && !keep_in_host(*id))
            .collect();
        for id in doomed {
            if let Some(prev) = self.entries.remove(&id) {
                revoke(prev.url);
            }
        }
    }

    /// Evicts least-recently-used inactive entries until `len() <= max_entries` (or no
    /// inactive entries remain). Active mounted ids are never revoked while visible.
    pub fn evict_inactive<F: FnMut(U)>(&mut self, active_ids: &HashSet<u64>, mut revoke: F) {
        while self.entries.len() > self.max_entries {
            let victim = self
                .entries
                .iter()
                .filter(|(id, _)| !active_ids.contains(id))
                .min_by_key(|&(&id, entry)| (entry.last_used, id))
                .map(|(&id, _)| id);
            let Some(id) = victim else {
                break;
            };
            if let Some(prev) = self.entries.remove(&id) {
                revoke(prev.url);
            }
        }
    }

    /// Revokes every cached URL and empties the cache.
    pub fn clear<F: FnMut(U)>(&mut self, mut revoke: F) {
        for (_, entry) in self.entries.drain() {
            revoke(entry.url);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn contains(&self, id: u64) -> bool {
        self.entries.contains_key(&id)
    }
}

/// Pure DOM-free slot and object-URL bookkeeping shared between the browser's
/// `AvatarLayer` and native unit tests: tracks active `<img>` slots, caches one PNG
/// `blob:` URL per avatar id, destroys every slot and revokes the URL of any failed id
/// before updating `last_placements`, and notifies [`AvatarHost`] of failed and succeeded
/// avatar ids.
///
/// Intentionally does not implement `Debug` so cached URLs and ids cannot be logged.
pub struct AvatarSlots<S, U> {
    last_placements: Vec<AvatarPlacement>,
    slots: HashMap<AvatarKey, S>,
    urls: AvatarUrlCache<U>,
}

impl<S, U> Default for AvatarSlots<S, U> {
    fn default() -> Self {
        Self {
            last_placements: Vec::new(),
            slots: HashMap::new(),
            urls: AvatarUrlCache::default(),
        }
    }
}

impl<S, U> AvatarSlots<S, U> {
    #[cfg(test)]
    fn with_max_cached_urls(max_entries: usize) -> Self {
        Self {
            last_placements: Vec::new(),
            slots: HashMap::new(),
            urls: AvatarUrlCache::new(max_entries),
        }
    }

    /// Destroys every active slot first, then revokes every cached object URL (on logout,
    /// need-login, need-reauth, or shell stop).
    pub fn clear<O: SlotOps<S, U>>(&mut self, ops: &mut O) {
        for (_, slot) in self.slots.drain() {
            ops.destroy(slot);
        }
        self.urls.clear(|url| ops.revoke_url(url));
        self.last_placements.clear();
    }

    /// Destroys every active slot for `id`, revokes any cached URL for `id`, and drops
    /// `id` from `last_placements` (used when an `<img>` fires an `error` event). Returns
    /// whether `id` was active or cached.
    pub fn invalidate_id<O: SlotOps<S, U>>(&mut self, id: u64, ops: &mut O) -> bool {
        let mut had_any = false;
        let doomed: Vec<AvatarKey> = self
            .slots
            .keys()
            .copied()
            .filter(|k| k.avatar_id == id)
            .collect();
        for key in doomed {
            if let Some(slot) = self.slots.remove(&key) {
                ops.destroy(slot);
                had_any = true;
            }
        }
        if self.urls.remove(id, |url| ops.revoke_url(url)) {
            had_any = true;
        }
        let before = self.last_placements.len();
        self.last_placements.retain(|p| p.id != id);
        if self.last_placements.len() != before {
            had_any = true;
        }
        had_any
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn contains_avatar(&self, avatar_id: u64) -> bool {
        self.slots.keys().any(|k| k.avatar_id == avatar_id)
    }

    fn destroy_failed_slots<O: SlotOps<S, U>>(&mut self, failed: &[u64], ops: &mut O) {
        if failed.is_empty() {
            return;
        }
        // Destroy all slots first so no mounted `<img>` references a URL as it is revoked.
        let doomed: Vec<AvatarKey> = self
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
        for &id in failed {
            self.urls.remove(id, |url| ops.revoke_url(url));
        }
    }

    /// Reconciles `host.avatar_placements()` into `self.slots` and reports any immediate
    /// slot-creation failures back to `host`.
    ///
    /// Does NOT call `host.on_browser_avatar_succeeded`: `<img>` decoding is asynchronous, so
    /// success is reported only when the `<img>` fires its `load` event (`M2`), ensuring
    /// undecodable payloads accumulate exponential backoff instead of retrying every second.
    pub fn sync_with_host<H: AvatarHost, O: SlotOps<S, U>>(
        &mut self,
        host: &mut H,
        ops: &mut O,
    ) -> Vec<u64> {
        let (changed, failed) = self.sync(host, ops);
        if changed {
            for &id in &failed {
                host.on_browser_avatar_failed(id);
            }
        }
        failed
    }

    /// Reconciles `host.avatar_placements()` against `self.slots` and `self.urls`.
    /// Returns `(changed, failed_ids)`.
    fn sync<H: AvatarHost, O: SlotOps<S, U>>(&mut self, host: &H, ops: &mut O) -> (bool, Vec<u64>) {
        let placements = host.avatar_placements();
        if self.last_placements == placements {
            return (false, Vec::new());
        }

        let active: HashSet<AvatarKey> = self.slots.keys().copied().collect();
        let Some(diff) = diff_placements(&self.last_placements, &active, placements) else {
            return (false, Vec::new());
        };

        for key in diff.remove {
            if let Some(slot) = self.slots.remove(&key) {
                ops.destroy(slot);
            }
        }
        for (key, geom) in diff.update {
            if let Some(slot) = self.slots.get_mut(&key) {
                ops.apply_geometry(slot, geom);
            }
            self.urls.touch(key.avatar_id);
        }

        let mut failed: Vec<u64> = Vec::new();
        let record_failed = |failed: &mut Vec<u64>, id: u64| {
            if !failed.contains(&id) {
                failed.push(id);
            }
        };

        for (key, geom) in diff.create {
            if failed.contains(&key.avatar_id) {
                continue;
            }
            let created = if let Some(url) = self.urls.get_touch(key.avatar_id) {
                ops.create(key, url, geom)
            } else {
                let Some((bytes, mime)) = host.avatar_bytes(key.avatar_id) else {
                    record_failed(&mut failed, key.avatar_id);
                    continue;
                };
                let Some(url) = ops.create_url(bytes, mime) else {
                    record_failed(&mut failed, key.avatar_id);
                    continue;
                };
                let url = self
                    .urls
                    .insert(key.avatar_id, url, |old| ops.revoke_url(old));
                ops.create(key, url, geom)
            };
            if let Some(slot) = created {
                self.slots.insert(key, slot);
            } else {
                record_failed(&mut failed, key.avatar_id);
            }
        }

        // Destroy EVERY slot and revoke the cached URL belonging to any failed avatar id
        // before updating `last_placements`, so sibling occurrences cannot linger and a
        // URL created just before a failed attach is revoked immediately.
        self.destroy_failed_slots(&failed, ops);

        let active_ids: HashSet<u64> = self.slots.keys().map(|k| k.avatar_id).collect();
        self.urls.prune(
            &active_ids,
            |id| host.has_avatar(id),
            |url| {
                ops.revoke_url(url);
            },
        );
        self.urls
            .evict_inactive(&active_ids, |url| ops.revoke_url(url));

        self.last_placements = placed_without_failed(placements, &failed);
        (true, failed)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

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

    fn preview_placement(
        id: u64,
        x: u16,
        y: u16,
        height: u16,
        skip: u16,
        total_rows: u16,
        kind: AvatarKind,
    ) -> AvatarPlacement {
        AvatarPlacement {
            id,
            x,
            y,
            width: 4,
            height,
            skip,
            total_rows,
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
    fn scroll_reuses_visible_slots_including_clipped_previews() {
        let before = vec![
            preview_placement(10, 2, 3, 2, 0, 2, AvatarKind::Room),
            preview_placement(11, 2, 5, 2, 0, 2, AvatarKind::User),
        ];
        let active: HashSet<_> = keyed_slots(&before).into_iter().map(|(k, _)| k).collect();
        // Scroll down 1 row: id 10 becomes top-clipped (same key -> update, NOT recreate!),
        // id 11 moves up 1 row, id 12 enters bottom-clipped.
        let after = vec![
            preview_placement(10, 2, 3, 1, 1, 2, AvatarKind::Room),
            preview_placement(11, 2, 4, 2, 0, 2, AvatarKind::User),
            preview_placement(12, 2, 6, 1, 0, 2, AvatarKind::Room),
        ];
        let diff = diff_placements(&before, &active, &after).expect("scroll changes placements");
        assert!(diff.remove.is_empty());
        assert_eq!(diff.create.len(), 1);
        assert_eq!(diff.create[0].0.avatar_id, 12);
        assert_eq!(diff.create[0].1.clip_edge(), ClipEdge::Bottom);
        assert_eq!(diff.update.len(), 2);
        assert_eq!(diff.update[0].0.avatar_id, 10);
        assert_eq!(diff.update[0].1.skip, 1);
        assert_eq!(diff.update[0].1.h, 1);
        assert_eq!(diff.update[0].1.total_rows, 2);
        assert_eq!(diff.update[0].1.clip_edge(), ClipEdge::Top);
        assert_eq!(diff.update[1].0.avatar_id, 11);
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
    fn evicted_and_reloaded_avatar_with_new_id_replaces_slot() {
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
    fn clip_edges_match_two_line_previews() {
        assert_eq!(clip_edge(0, 2, 2), ClipEdge::None);
        assert_eq!(clip_edge(0, 2, 2).class_name(), None);

        // Top half of a 2-row avatar (bottom edge scrolled off screen).
        assert_eq!(clip_edge(0, 1, 2), ClipEdge::Bottom);
        assert_eq!(
            clip_edge(0, 1, 2).class_name(),
            Some("mr-avatar-clip-bottom")
        );

        // Bottom half of a 2-row avatar (top row scrolled off screen).
        assert_eq!(clip_edge(1, 1, 2), ClipEdge::Top);
        assert_eq!(clip_edge(1, 1, 2).class_name(), Some("mr-avatar-clip-top"));

        // Middle slice of a 3-row avatar.
        assert_eq!(clip_edge(1, 1, 3), ClipEdge::Both);
        assert_eq!(clip_edge(1, 1, 3).class_name(), Some("mr-avatar-clip-both"));
    }

    #[test]
    fn kind_classes_distinguish_users_and_rooms() {
        assert_eq!(kind_class(AvatarKind::User), "mr-avatar-user");
        assert_eq!(kind_class(AvatarKind::Room), "mr-avatar-room");
        assert_eq!(kind_class(AvatarKind::Emote), "mr-avatar-emote");
    }

    #[test]
    fn url_cache_revokes_on_replace_prune_evict_and_clear() {
        let mut cache = AvatarUrlCache::new(2);
        let mut revoked: Vec<u32> = Vec::new();

        // Insert & replace under the same id revokes the previous URL immediately.
        assert_eq!(*cache.insert(1, 100, |u| revoked.push(u)), 100);
        assert_eq!(*cache.insert(1, 101, |u| revoked.push(u)), 101);
        assert_eq!(revoked, vec![100]);

        // Insert 2 and 3; mark 1 active so LRU eviction skips 1 and evicts oldest inactive (2).
        cache.insert(2, 200, |u| revoked.push(u));
        cache.insert(3, 300, |u| revoked.push(u));
        let active = HashSet::from([1]);
        cache.evict_inactive(&active, |u| revoked.push(u));
        assert_eq!(revoked, vec![100, 200]);
        assert_eq!(cache.len(), 2);
        assert!(cache.contains(1));
        assert!(!cache.contains(2));
        assert!(cache.contains(3));

        // Prune revokes inactive ids missing from the host store, keeping active ones.
        cache.prune(&active, |_id| false, |u| revoked.push(u));
        assert_eq!(revoked, vec![100, 200, 300]);
        assert!(cache.contains(1));
        assert_eq!(cache.len(), 1);

        // Clear revokes everything remaining.
        cache.clear(|u| revoked.push(u));
        assert_eq!(revoked, vec![100, 200, 300, 101]);
        assert_eq!(cache.len(), 0);
    }

    #[derive(Debug, Clone)]
    struct FakeSlot {
        key: AvatarKey,
        url: u32,
        geom: SlotGeometry,
    }

    #[derive(Default)]
    struct FakeOps {
        next_url: u32,
        fail_create_url: HashSet<u64>,
        fail_create: HashSet<(u64, u16)>,
        created_urls: Vec<u32>,
        revoked_urls: Vec<u32>,
        geom_updates: usize,
        destroyed: Vec<AvatarKey>,
        events: Vec<&'static str>,
    }

    impl SlotOps<FakeSlot, u32> for FakeOps {
        fn create_url(&mut self, bytes: &[u8], _mime: &'static str) -> Option<u32> {
            // Tests encode the avatar id in the first 8 bytes of the fake payload.
            let id = u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?);
            if self.fail_create_url.contains(&id) {
                return None;
            }
            self.next_url += 1;
            let url = self.next_url;
            self.created_urls.push(url);
            self.events.push("create_url");
            Some(url)
        }

        fn revoke_url(&mut self, url: u32) {
            self.revoked_urls.push(url);
            self.events.push("revoke_url");
        }

        fn apply_geometry(&mut self, slot: &mut FakeSlot, geom: SlotGeometry) {
            if slot.geom != geom {
                slot.geom = geom;
                self.geom_updates += 1;
                self.events.push("apply_geometry");
            }
        }

        fn create(&mut self, key: AvatarKey, url: &u32, geom: SlotGeometry) -> Option<FakeSlot> {
            if self.fail_create.contains(&(key.avatar_id, key.occurrence)) {
                return None;
            }
            self.events.push("create_slot");
            Some(FakeSlot {
                key,
                url: *url,
                geom,
            })
        }

        fn destroy(&mut self, slot: FakeSlot) {
            self.destroyed.push(slot.key);
            self.events.push("destroy_slot");
        }
    }

    struct MockHost {
        placements: Vec<AvatarPlacement>,
        available: HashMap<u64, ([u8; 8], &'static str)>,
        fail_encode: HashSet<u64>,
        encode_calls: Cell<usize>,
        failed: Vec<u64>,
        succeeded: Vec<u64>,
    }

    impl MockHost {
        fn new(placements: Vec<AvatarPlacement>) -> Self {
            let available = placements
                .iter()
                .map(|p| (p.id, (p.id.to_le_bytes(), "image/jpeg")))
                .collect();
            Self {
                placements,
                available,
                fail_encode: HashSet::new(),
                encode_calls: Cell::new(0),
                failed: Vec::new(),
                succeeded: Vec::new(),
            }
        }
    }

    impl AvatarHost for MockHost {
        fn avatar_placements(&self) -> &[AvatarPlacement] {
            &self.placements
        }

        fn has_avatar(&self, id: u64) -> bool {
            self.available.contains_key(&id)
        }

        fn avatar_bytes(&self, id: u64) -> Option<(&[u8], &'static str)> {
            self.encode_calls.set(self.encode_calls.get() + 1);
            if self.fail_encode.contains(&id) {
                return None;
            }
            let (bytes, mime) = self.available.get(&id)?;
            Some((bytes.as_slice(), *mime))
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
    fn url_is_reused_across_duplicates_and_room_switches_then_revoked_on_clear() {
        let mut host = MockHost::new(vec![
            placement(10, 2, 3, AvatarKind::Room),
            placement(10, 2, 5, AvatarKind::Room),
            placement(20, 2, 7, AvatarKind::User),
        ]);
        let mut state: AvatarSlots<FakeSlot, u32> = AvatarSlots::default();
        let mut ops = FakeOps::default();

        // Frame 1: two occurrences of id 10 share ONE URL; id 20 gets its own URL.
        let failed = state.sync_with_host(&mut host, &mut ops);
        assert!(failed.is_empty());
        assert_eq!(state.len(), 3);
        assert_eq!(host.encode_calls.get(), 2);
        assert_eq!(ops.created_urls.len(), 2);
        assert!(ops.revoked_urls.is_empty());
        let occ0_url = state.slots[&AvatarKey {
            avatar_id: 10,
            occurrence: 0,
        }]
            .url;
        let occ1_url = state.slots[&AvatarKey {
            avatar_id: 10,
            occurrence: 1,
        }]
            .url;
        assert_eq!(occ0_url, occ1_url);

        // Steady frame: zero DOM or URL work.
        ops.events.clear();
        state.sync_with_host(&mut host, &mut ops);
        assert!(ops.events.is_empty());

        // Enter room (no avatars shown): slots destroyed, URLs stay cached for fast return.
        host.placements.clear();
        state.sync_with_host(&mut host, &mut ops);
        assert_eq!(state.len(), 0);
        assert_eq!(state.urls.len(), 2);
        assert!(ops.revoked_urls.is_empty());

        // Return to room list: exact same URLs reused, zero new encode or create_url calls.
        host.placements = vec![
            placement(10, 2, 3, AvatarKind::Room),
            placement(20, 2, 7, AvatarKind::User),
        ];
        state.sync_with_host(&mut host, &mut ops);
        assert_eq!(state.len(), 2);
        assert_eq!(host.encode_calls.get(), 2);
        assert_eq!(ops.created_urls.len(), 2);
        assert_eq!(
            state.slots[&AvatarKey {
                avatar_id: 10,
                occurrence: 0,
            }]
                .url,
            occ0_url
        );
        assert!(ops.revoked_urls.is_empty());

        // Logout / stop clears slots BEFORE revoking every cached URL.
        ops.events.clear();
        state.clear(&mut ops);
        assert_eq!(state.len(), 0);
        assert_eq!(state.urls.len(), 0);
        assert_eq!(ops.revoked_urls.len(), 2);
        let last_destroy = ops
            .events
            .iter()
            .rposition(|&e| e == "destroy_slot")
            .unwrap();
        let first_revoke = ops.events.iter().position(|&e| e == "revoke_url").unwrap();
        assert!(
            last_destroy < first_revoke,
            "slots must be destroyed before revoking their URLs"
        );
    }

    #[test]
    fn lru_eviction_and_prune_keep_live_urls_bounded_and_never_evict_active() {
        let mut host = MockHost::new(vec![
            placement(1, 2, 1, AvatarKind::Room),
            placement(2, 2, 2, AvatarKind::Room),
            placement(3, 2, 3, AvatarKind::Room),
        ]);
        host.available
            .extend([4u64, 5].map(|id| (id, (id.to_le_bytes(), "image/png"))));
        // Cap = 2, but 3 are active on frame 1 -> none evicted while visible!
        let mut state: AvatarSlots<FakeSlot, u32> = AvatarSlots::with_max_cached_urls(2);
        let mut ops = FakeOps::default();

        state.sync_with_host(&mut host, &mut ops);
        assert_eq!(state.urls.len(), 3);
        assert!(ops.revoked_urls.is_empty());

        // Hide ids 1 & 2 (leaving only 3 active): oldest inactive (1) evicted down to cap 2.
        host.placements = vec![placement(3, 2, 3, AvatarKind::Room)];
        state.sync_with_host(&mut host, &mut ops);
        assert_eq!(state.urls.len(), 2);
        assert_eq!(ops.revoked_urls.len(), 1);
        assert!(!state.urls.contains(1));
        assert!(state.urls.contains(2));
        assert!(state.urls.contains(3));

        // Evict id 2 from host store -> next sync prunes id 2 immediately.
        host.available.remove(&2);
        host.placements = vec![
            placement(3, 2, 3, AvatarKind::Room),
            placement(4, 2, 4, AvatarKind::User),
        ];
        state.sync_with_host(&mut host, &mut ops);
        assert!(!state.urls.contains(2));
        assert!(state.urls.contains(3));
        assert!(state.urls.contains(4));
        assert_eq!(ops.revoked_urls.len(), 2);

        state.clear(&mut ops);
        assert_eq!(ops.revoked_urls.len(), ops.created_urls.len());
    }

    #[test]
    fn failed_create_destroys_siblings_revokes_new_url_and_reports_host() {
        let id_x = 10;
        let id_y = 20;
        let mut host = MockHost::new(vec![
            placement(id_x, 2, 3, AvatarKind::Room),
            placement(id_x, 2, 5, AvatarKind::Room),
            placement(id_y, 2, 7, AvatarKind::User),
        ]);

        // Occurrence 0 succeeds (creating URL for X), occurrence 1 fails: occurrence 0
        // MUST be destroyed AND X's newly created URL MUST be revoked immediately.
        let mut state: AvatarSlots<FakeSlot, u32> = AvatarSlots::default();
        let mut ops = FakeOps::default();
        ops.fail_create.insert((id_x, 1));
        let failed = state.sync_with_host(&mut host, &mut ops);
        assert_eq!(failed, vec![id_x]);
        assert_eq!(host.failed, vec![id_x]);
        assert!(
            host.succeeded.is_empty(),
            "slot creation must not report success before async <img> load fires"
        );
        assert!(!state.contains_avatar(id_x));
        assert!(!state.urls.contains(id_x));
        assert!(state.contains_avatar(id_y));
        assert_eq!(state.len(), 1);
        assert_eq!(ops.revoked_urls.len(), 1);
        assert!(
            ops.destroyed
                .iter()
                .any(|k| k.avatar_id == id_x && k.occurrence == 0),
            "working sibling slot (X, occ 0) must be destroyed on failure"
        );

        // Next frame during cooldown: host emits only Y -> steady, zero work.
        let failed2 = state.sync_with_host(&mut host, &mut ops);
        assert!(failed2.is_empty());
        assert!(!state.contains_avatar(id_x));

        // Clean up and verify every created URL was revoked.
        state.clear(&mut ops);
        assert_eq!(ops.revoked_urls.len(), ops.created_urls.len());
    }

    #[test]
    fn failed_first_attach_revokes_newly_created_url_immediately() {
        let mut host = MockHost::new(vec![placement(55, 2, 3, AvatarKind::User)]);
        let mut state: AvatarSlots<FakeSlot, u32> = AvatarSlots::default();
        let mut ops = FakeOps::default();
        ops.fail_create.insert((55, 0));

        let failed = state.sync_with_host(&mut host, &mut ops);
        assert_eq!(failed, vec![55]);
        assert_eq!(host.failed, vec![55]);
        assert_eq!(state.len(), 0);
        assert!(!state.urls.contains(55));
        assert_eq!(ops.created_urls.len(), 1);
        assert_eq!(ops.revoked_urls, ops.created_urls);
    }

    #[test]
    fn png_encode_or_create_url_failure_reports_host_without_leaking() {
        let mut host = MockHost::new(vec![
            placement(1, 2, 1, AvatarKind::Room),
            placement(2, 2, 2, AvatarKind::User),
            placement(3, 2, 3, AvatarKind::User),
        ]);
        host.fail_encode.insert(1);
        let mut state: AvatarSlots<FakeSlot, u32> = AvatarSlots::default();
        let mut ops = FakeOps::default();
        ops.fail_create_url.insert(2);

        let failed = state.sync_with_host(&mut host, &mut ops);
        assert_eq!(failed, vec![1, 2]);
        assert_eq!(host.failed, vec![1, 2]);
        assert!(
            host.succeeded.is_empty(),
            "slot creation must not report success before async <img> load fires"
        );
        assert_eq!(state.len(), 1);
        assert_eq!(ops.created_urls.len(), 1);

        state.clear(&mut ops);
        assert_eq!(ops.revoked_urls.len(), ops.created_urls.len());
    }

    #[test]
    fn invalidate_id_destroys_slots_revokes_url_and_allows_retry() {
        let mut host = MockHost::new(vec![
            placement(7, 2, 1, AvatarKind::Room),
            placement(7, 2, 3, AvatarKind::Room),
            placement(8, 2, 5, AvatarKind::User),
        ]);
        let mut state: AvatarSlots<FakeSlot, u32> = AvatarSlots::default();
        let mut ops = FakeOps::default();
        state.sync_with_host(&mut host, &mut ops);
        assert_eq!(state.len(), 3);
        assert_eq!(ops.created_urls.len(), 2);

        // Simulated `<img>` error event for id 7 invalidates both slots and its URL.
        assert!(state.invalidate_id(7, &mut ops));
        assert!(!state.invalidate_id(7, &mut ops));
        assert_eq!(state.len(), 1);
        assert!(!state.contains_avatar(7));
        assert!(!state.urls.contains(7));
        assert_eq!(ops.revoked_urls.len(), 1);

        // Next sync with id 7 back creates a fresh URL and slots cleanly.
        state.sync_with_host(&mut host, &mut ops);
        assert_eq!(state.len(), 3);
        assert_eq!(ops.created_urls.len(), 3);

        state.clear(&mut ops);
        assert_eq!(ops.revoked_urls.len(), ops.created_urls.len());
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

        app.on_browser_avatar_failed(7);
        assert!(app.take_dirty());
        let mut state: AvatarSlots<FakeSlot, u32> = AvatarSlots::default();
        let mut ops = FakeOps::default();
        assert!(state.sync_with_host(&mut app, &mut ops).is_empty());
    }

    /// Discriminates `images M2` against the REAL `App`/`ImageStore` backoff state:
    /// slot creation in `AvatarSlots::sync_with_host` must NOT call
    /// `on_browser_avatar_succeeded`, so consecutive async `<img>` error events actually
    /// double the store's real retry deadline (`~1 s` -> `~2 s`) until `load` succeeds.
    #[test]
    fn undecodable_avatar_accumulates_backoff_until_async_load_succeeds() {
        use std::time::Duration;

        use matrix_rat_engine::engine::{ColorScheme, Config, Instant, NothingHere, Platform};

        struct RealBackoffHost {
            app: App,
            placements: Vec<AvatarPlacement>,
            succeeded_calls: Vec<u64>,
        }

        impl AvatarHost for RealBackoffHost {
            fn avatar_placements(&self) -> &[AvatarPlacement] {
                &self.placements
            }
            fn has_avatar(&self, _id: u64) -> bool {
                true
            }
            fn avatar_bytes(&self, _id: u64) -> Option<(&[u8], &'static str)> {
                Some((b"bad-image-payload", "image/png"))
            }
            fn on_browser_avatar_failed(&mut self, id: u64) {
                self.app.on_browser_avatar_failed(id);
            }
            fn on_browser_avatar_succeeded(&mut self, id: u64) {
                self.succeeded_calls.push(id);
                self.app.on_browser_avatar_succeeded(id);
            }
        }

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

        let mut host = RealBackoffHost {
            app,
            placements: vec![placement(42, 2, 1, AvatarKind::User)],
            succeeded_calls: Vec::new(),
        };
        let mut state: AvatarSlots<FakeSlot, u32> = AvatarSlots::default();
        let mut ops = FakeOps::default();

        // Attempt 1: slot created -> does NOT clear backoff -> `<img>` error -> real 1 s backoff.
        assert!(state.sync_with_host(&mut host, &mut ops).is_empty());
        assert!(host.succeeded_calls.is_empty());
        assert!(state.contains_avatar(42));
        assert!(state.invalidate_id(42, &mut ops));
        let t1 = Instant::now();
        host.on_browser_avatar_failed(42);
        let retry1 = host
            .app
            .avatar_retry_at(42)
            .expect("1st failure must record retry deadline in ImageStore");
        let wait1 = retry1.saturating_duration_since(t1);
        assert!(
            wait1 >= Duration::from_millis(800) && wait1 <= Duration::from_millis(1500),
            "expected ~1 s first backoff from store, got {wait1:?}"
        );

        // Attempt 2: slot created again -> STILL does NOT clear backoff -> 2nd `<img>` error
        // doubles the store's real retry deadline to ~2 s (on f3a0c4d sync_with_host called
        // on_browser_avatar_succeeded and reset wait2 back to ~1 s).
        assert!(state.sync_with_host(&mut host, &mut ops).is_empty());
        assert!(
            host.succeeded_calls.is_empty(),
            "sync_with_host must not reset retry state before `<img>` load"
        );
        assert!(state.invalidate_id(42, &mut ops));
        let t2 = Instant::now();
        host.on_browser_avatar_failed(42);
        let retry2 = host
            .app
            .avatar_retry_at(42)
            .expect("2nd failure must record retry deadline in ImageStore");
        let wait2 = retry2.saturating_duration_since(t2);
        assert!(
            wait2 >= Duration::from_millis(1700),
            "expected doubled ~2 s backoff from store, got wait1={wait1:?} wait2={wait2:?}"
        );
        assert!(
            wait2 > wait1,
            "store backoff did not grow: {wait1:?} -> {wait2:?}"
        );

        // Once a retry actually fires `load`, host clears store retry state so any future
        // failure restarts at ~1 s.
        assert!(state.sync_with_host(&mut host, &mut ops).is_empty());
        assert!(state.contains_avatar(42));
        host.on_browser_avatar_succeeded(42);
        assert_eq!(host.succeeded_calls, vec![42]);
        assert!(host.app.avatar_retry_at(42).is_none());

        state.clear(&mut ops);
        assert_eq!(ops.revoked_urls.len(), ops.created_urls.len());
    }

    fn cutout(x: u16, y: u16, width: u16, height: u16) -> BackdropRect {
        BackdropRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn avatars_clip_path_formats_disjoint_cutouts_and_guards_bad_metrics() {
        // Empty cutouts -> None.
        assert_eq!(
            format_avatars_clip_path(&[], (9.0, 18.0), (900.0, 600.0)),
            None
        );
        // Empty-only rect -> None.
        assert_eq!(
            format_avatars_clip_path(&[cutout(5, 5, 0, 4)], (9.0, 18.0), (900.0, 600.0)),
            None
        );
        // Non-finite / non-positive cell_size or outer_px -> None.
        let one = [cutout(10, 4, 20, 6)];
        assert_eq!(
            format_avatars_clip_path(&one, (0.0, 18.0), (900.0, 600.0)),
            None
        );
        assert_eq!(
            format_avatars_clip_path(&one, (9.0, f32::NAN), (900.0, 600.0)),
            None
        );
        assert_eq!(
            format_avatars_clip_path(&one, (9.0, 18.0), (f64::INFINITY, 600.0)),
            None
        );
        assert_eq!(
            format_avatars_clip_path(&one, (9.0, 18.0), (900.0, -1.0)),
            None
        );

        // Single cutout -> outer rect + 1 hole subpath.
        let outer = avatars_clip_outer_px((100, 30), (9.0, 18.0), (800.0, 500.0));
        assert_eq!(outer, (902.0, 542.0));
        assert_eq!(
            format_avatars_clip_path(&one, (9.0, 18.0), outer).as_deref(),
            Some(
                "path(evenodd, \"M0 0 H902.00 V542.00 H0 Z M90.00 72.00 H270.00 V180.00 H90.00 Z\")"
            )
        );

        // Two cutouts (corner pill + context menu) -> outer rect + 2 hole subpaths (3 'M' commands).
        let two = [cutout(68, 22, 10, 1), cutout(20, 8, 24, 10)];
        let css = format_avatars_clip_path(&two, (10.0, 20.0), (1002.0, 602.0)).unwrap();
        assert_eq!(css.matches("M").count(), 3);
        assert_eq!(
            css,
            "path(evenodd, \"M0 0 H1002.00 V602.00 H0 Z M680.00 440.00 H780.00 V460.00 H680.00 Z M200.00 160.00 H440.00 V360.00 H200.00 Z\")"
        );
    }

    #[test]
    fn avatars_clip_cache_memoizes_steady_frames_and_clears() {
        let mut cache = AvatarsClipCache::default();
        let outer = (902.0, 542.0);
        // Empty -> empty performs zero DOM writes.
        assert_eq!(cache.update(&[], (9.0, 18.0), outer), None);

        let one = [cutout(10, 4, 20, 6)];
        let first = cache.update(&one, (9.0, 18.0), outer);
        assert!(matches!(first, Some(Some(ref s)) if s.starts_with("path(evenodd, ")));
        // Steady frame with identical inputs -> zero DOM writes.
        assert_eq!(cache.update(&one, (9.0, 18.0), outer), None);

        // Changed cell size invalidates memo.
        let second = cache.update(&one, (10.0, 18.0), outer);
        assert!(matches!(second, Some(Some(_))));

        // Invalid cell size clears active clip property.
        assert_eq!(cache.update(&one, (0.0, 18.0), outer), Some(None));
        // Already cleared -> zero DOM writes.
        assert_eq!(cache.update(&[], (9.0, 18.0), outer), None);

        // Active clip followed by empty -> removes property once, then no-op.
        assert!(matches!(
            cache.update(&one, (9.0, 18.0), outer),
            Some(Some(_))
        ));
        assert_eq!(cache.update(&[], (9.0, 18.0), outer), Some(None));
        assert_eq!(cache.update(&[], (9.0, 18.0), outer), None);

        // Explicit clear() reports whether a property must be removed.
        assert!(!cache.clear());
        assert!(matches!(
            cache.update(&one, (9.0, 18.0), outer),
            Some(Some(_))
        ));
        assert!(cache.clear());
        assert!(!cache.clear());
    }
}
