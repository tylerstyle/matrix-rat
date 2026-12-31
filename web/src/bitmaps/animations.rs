//! Moving pictures. They are played by an `<img>` of the page, which needs the file as it came: the
//! page keeps the files of some of them, up to a number and to so many bytes
//! ([`anim_cache_limits`]). When a new one needs the room, the one that was used longest ago goes,
//! but none that plays at the moment. If these need it all, the new one is not kept. Only when the
//! limits themselves get smaller, one that plays may have to go.

#[cfg(any(target_family = "wasm", test))]
use std::cell::Cell;
#[cfg(any(target_family = "wasm", test))]
use std::collections::HashSet;

/// Maximum animated compressed blobs and total bytes retained in JS outside wasm memory.
pub const MAX_ANIM_BLOBS_DESKTOP: usize = 16;
pub const MAX_ANIM_BYTES_DESKTOP: usize = 24 * 1024 * 1024;
pub const MAX_ANIM_BLOBS_TOUCH: usize = 8;
pub const MAX_ANIM_BYTES_TOUCH: usize = 10 * 1024 * 1024;

/// Per-file compressed byte limit for animated pictures in the browser.
pub const BROWSER_ANIM_FILE_LIMIT_DESKTOP: u64 = 10 * 1024 * 1024;
pub const BROWSER_ANIM_FILE_LIMIT_TOUCH: u64 = 4 * 1024 * 1024;

/// Returns the per-file animated picture byte cap for desktop or touch/coarse screens.
pub const fn browser_anim_file_limit(coarse: bool) -> u64 {
    if coarse {
        BROWSER_ANIM_FILE_LIMIT_TOUCH
    } else {
        BROWSER_ANIM_FILE_LIMIT_DESKTOP
    }
}

/// Returns `(max_blobs, max_bytes)` for `AnimBlobCache` on desktop or touch/coarse screens.
pub const fn anim_cache_limits(coarse: bool) -> (usize, usize) {
    if coarse {
        (MAX_ANIM_BLOBS_TOUCH, MAX_ANIM_BYTES_TOUCH)
    } else {
        (MAX_ANIM_BLOBS_DESKTOP, MAX_ANIM_BYTES_DESKTOP)
    }
}

#[cfg(any(target_family = "wasm", test))]
struct AnimBlobEntry<P> {
    payload: P,
    byte_len: usize,
    last_used: Cell<u64>,
}

#[cfg(any(target_family = "wasm", test))]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct AnimInsertOutcome {
    pub(crate) stored: bool,
    pub(crate) evicted: Vec<u64>,
}

/// Bounded LRU store for compressed animated image payloads (`web_sys::Blob` on wasm32,
/// keeping animated bytes completely outside wasm linear memory). Tracks a monotonic `rev`
/// bumped on every insert, eviction, remove, or clear so `PictureSlots::sync` compares one
/// integer on steady frames.
#[cfg(any(target_family = "wasm", test))]
pub(crate) struct AnimBlobCache<P> {
    entries: std::collections::HashMap<u64, AnimBlobEntry<P>>,
    pinned: HashSet<u64>,
    total_bytes: usize,
    max_blobs: usize,
    max_bytes: usize,
    clock: Cell<u64>,
    rev: u64,
}

#[cfg(any(target_family = "wasm", test))]
impl<P> Default for AnimBlobCache<P> {
    fn default() -> Self {
        Self::with_limits(MAX_ANIM_BLOBS_DESKTOP, MAX_ANIM_BYTES_DESKTOP)
    }
}

#[cfg(any(target_family = "wasm", test))]
impl<P> AnimBlobCache<P> {
    pub(crate) fn with_limits(max_blobs: usize, max_bytes: usize) -> Self {
        Self {
            entries: std::collections::HashMap::new(),
            pinned: HashSet::new(),
            total_bytes: 0,
            max_blobs: max_blobs.max(1),
            max_bytes: max_bytes.max(1),
            clock: Cell::new(0),
            rev: 0,
        }
    }

    fn bump_clock(&self) -> u64 {
        let next = self.clock.get().wrapping_add(1);
        self.clock.set(next);
        next
    }

    fn bump_rev(&mut self) {
        self.rev = self.rev.wrapping_add(1);
    }

    pub(crate) fn rev(&self) -> u64 {
        self.rev
    }

    pub(crate) fn get(&self, id: u64) -> Option<&P> {
        self.entries.get(&id).map(|entry| &entry.payload)
    }

    pub(crate) fn contains(&self, id: u64) -> bool {
        self.entries.contains_key(&id)
    }

    pub(crate) fn touch(&self, id: u64) {
        if let Some(entry) = self.entries.get(&id) {
            entry.last_used.set(self.bump_clock());
        }
    }

    /// Replaces the set of currently visible playing animation IDs (which cannot be
    /// evicted by incoming inserts) and touches each so LRU order stays accurate.
    pub(crate) fn set_pinned(&mut self, ids: &[u64]) {
        self.pinned.clear();
        for &id in ids {
            self.pinned.insert(id);
            self.touch(id);
        }
    }

    /// Updates count/byte caps and returns IDs evicted to satisfy the tighter limits
    /// (unpinned entries first, then oldest pinned entries if still over the cap).
    pub(crate) fn set_limits(&mut self, max_blobs: usize, max_bytes: usize) -> Vec<u64> {
        self.max_blobs = max_blobs.max(1);
        self.max_bytes = max_bytes.max(1);
        let evicted = self.evict(0, true);
        if !evicted.is_empty() {
            self.bump_rev();
        }
        evicted
    }

    /// Inserts `payload` under `id`, evicting ONLY unpinned entries by oldest
    /// `(last_used, id)`. If evicting all unpinned entries still leaves no room, refuses
    /// the insert without evicting any pinned entry (`stored: false`).
    pub(crate) fn insert(&mut self, id: u64, payload: P, byte_len: usize) -> AnimInsertOutcome {
        if byte_len > self.max_bytes {
            return AnimInsertOutcome::default();
        }
        let mut pinned_count = 0usize;
        let mut pinned_bytes = 0usize;
        for (&entry_id, entry) in &self.entries {
            if entry_id != id && self.pinned.contains(&entry_id) {
                pinned_count += 1;
                pinned_bytes = pinned_bytes.saturating_add(entry.byte_len);
            }
        }
        if pinned_count >= self.max_blobs || pinned_bytes.saturating_add(byte_len) > self.max_bytes
        {
            return AnimInsertOutcome::default();
        }
        if let Some(old) = self.entries.remove(&id) {
            self.total_bytes = self.total_bytes.saturating_sub(old.byte_len);
        }
        let evicted = self.evict_unpinned_for(byte_len);
        let now = self.bump_clock();
        self.entries.insert(
            id,
            AnimBlobEntry {
                payload,
                byte_len,
                last_used: Cell::new(now),
            },
        );
        self.total_bytes = self.total_bytes.saturating_add(byte_len);
        self.bump_rev();
        AnimInsertOutcome {
            stored: true,
            evicted,
        }
    }

    fn evict(&mut self, reserve_bytes: usize, allow_pinned: bool) -> Vec<u64> {
        let mut evicted = Vec::new();
        while self.entries.len() > self.max_blobs
            || self.total_bytes.saturating_add(reserve_bytes) > self.max_bytes
        {
            let oldest = self
                .entries
                .iter()
                .filter(|&(&id, _)| !self.pinned.contains(&id))
                .min_by_key(|&(&id, entry)| (entry.last_used.get(), id))
                .map(|(&id, _)| id)
                .or_else(|| {
                    allow_pinned.then(|| {
                        self.entries
                            .iter()
                            .min_by_key(|&(&id, entry)| (entry.last_used.get(), id))
                            .map(|(&id, _)| id)
                    })?
                });
            let Some(oldest_id) = oldest else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_id) {
                self.pinned.remove(&oldest_id);
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
                evicted.push(oldest_id);
            }
        }
        evicted
    }

    fn evict_unpinned_for(&mut self, new_bytes: usize) -> Vec<u64> {
        let mut evicted = Vec::new();
        while self.entries.len() >= self.max_blobs
            || self.total_bytes.saturating_add(new_bytes) > self.max_bytes
        {
            let Some(oldest_id) = self
                .entries
                .iter()
                .filter(|&(&id, _)| !self.pinned.contains(&id))
                .min_by_key(|&(&id, entry)| (entry.last_used.get(), id))
                .map(|(&id, _)| id)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_id) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
                evicted.push(oldest_id);
            }
        }
        evicted
    }

    pub(crate) fn remove(&mut self, ids: &[u64]) {
        let mut changed = false;
        for id in ids {
            self.pinned.remove(id);
            if let Some(removed) = self.entries.remove(id) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
                changed = true;
            }
        }
        if changed {
            self.bump_rev();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.pinned.clear();
        if !self.entries.is_empty() {
            self.entries.clear();
            self.total_bytes = 0;
            self.bump_rev();
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anim_blob_cache_enforces_lru_count_bytes_limits_and_rev() {
        assert_eq!(browser_anim_file_limit(false), 10 * 1024 * 1024);
        assert_eq!(browser_anim_file_limit(true), 4 * 1024 * 1024);
        assert_eq!(anim_cache_limits(false), (16, 24 * 1024 * 1024));
        assert_eq!(anim_cache_limits(true), (8, 10 * 1024 * 1024));

        let mut cache: AnimBlobCache<u8> = AnimBlobCache::with_limits(3, 100);
        let r0 = cache.rev();
        // Oversized single entry is refused without changing rev or evicting.
        assert_eq!(cache.insert(99, 9, 101), AnimInsertOutcome::default());
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.rev(), r0);

        assert_eq!(
            cache.insert(1, 1, 30),
            AnimInsertOutcome {
                stored: true,
                evicted: vec![]
            }
        );
        assert_eq!(
            cache.insert(2, 2, 30),
            AnimInsertOutcome {
                stored: true,
                evicted: vec![]
            }
        );
        assert_eq!(
            cache.insert(3, 3, 30),
            AnimInsertOutcome {
                stored: true,
                evicted: vec![]
            }
        );
        assert_eq!((cache.len(), cache.total_bytes()), (3, 90));
        // Touch 1 so 2 becomes least recently used.
        cache.touch(1);
        assert_eq!(
            cache.insert(4, 4, 30),
            AnimInsertOutcome {
                stored: true,
                evicted: vec![2]
            }
        );
        assert!(!cache.contains(2));
        assert_eq!(cache.get(1), Some(&1));
        assert!(cache.contains(1) && cache.contains(3) && cache.contains(4));

        // Pinned visible entries cannot be evicted by incoming inserts; insert is refused cleanly.
        cache.set_pinned(&[1, 3, 4]);
        assert_eq!(cache.insert(9, 9, 30), AnimInsertOutcome::default());
        assert!(cache.contains(1) && cache.contains(3) && cache.contains(4));
        assert!(!cache.contains(9));

        // Unpin entries, then byte cap evicts oldest until new entry fits (`set_pinned`
        // touched 1, 3, 4 in order so 1 is oldest, then 3).
        cache.set_pinned(&[]);
        assert_eq!(
            cache.insert(5, 5, 50),
            AnimInsertOutcome {
                stored: true,
                evicted: vec![1, 3]
            }
        );
        assert_eq!((cache.len(), cache.total_bytes()), (2, 80));

        // Tighter limits evict unpinned first, then oldest pinned entries if still over cap.
        cache.set_pinned(&[5]);
        assert_eq!(cache.set_limits(1, 50), vec![4]);
        assert_eq!((cache.len(), cache.total_bytes()), (1, 50));
        assert!(cache.contains(5));
        assert_eq!(cache.set_limits(1, 40), vec![5]);
        assert_eq!((cache.len(), cache.total_bytes()), (0, 0));

        assert!(cache.insert(6, 6, 10).stored);
        let r_before = cache.rev();
        cache.remove(&[6]);
        assert_ne!(cache.rev(), r_before);
        assert_eq!((cache.len(), cache.total_bytes()), (0, 0));

        assert!(cache.insert(7, 7, 10).stored);
        let r_clear = cache.rev();
        cache.clear();
        assert_ne!(cache.rev(), r_clear);
        assert_eq!((cache.len(), cache.total_bytes()), (0, 0));
    }
}
