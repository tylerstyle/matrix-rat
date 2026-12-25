//! Browser picture decoding via `createImageBitmap` and offscreen `<canvas>` sampling.
//!
//! Message pictures stay out of wasm linear memory: the worker verifies headers with
//! `imagesize`, the shell decodes compressed bytes into an `ImageBitmap` sized to
//! `target` via single-axis resize options (with a Safari < 17 / EXIF offscreen-canvas
//! fallback), stores bitmaps by opaque `u64` id, samples tiny RGBA buffers on demand for
//! half-blocks, and `.close()`s bitmaps immediately on eviction, close, or logout.

#[cfg(any(target_family = "wasm", test))]
use std::cell::{Cell, RefCell};
#[cfg(any(target_family = "wasm", test))]
use std::collections::{HashSet, VecDeque};
#[cfg(any(target_family = "wasm", test))]
use std::future::Future;
#[cfg(any(target_family = "wasm", test))]
use std::pin::Pin;
#[cfg(any(target_family = "wasm", test))]
use std::rc::Rc;
#[cfg(any(target_family = "wasm", test))]
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use matrix_rat_engine::engine::fit_within;

#[cfg(any(target_family = "wasm", test))]
pub(crate) const MAX_CONCURRENT_DECODES: usize = 2;

/// Reduced decode concurrency when the browser ignores or rejects `ImageBitmapOptions`
/// resize (Safari 16.4–16.6), preventing two unresized full-frame bitmaps from coexisting.
#[cfg(any(target_family = "wasm", test))]
pub(crate) const FALLBACK_CONCURRENT_DECODES: usize = 1;

/// Maximum unresized source pixels allowed when falling back to bare
/// `createImageBitmap(blob)` without resize options (12 MP ≈ 48 MiB RGBA). Photos larger
/// than this on Safari < 17 are refused cleanly rather than risking a WebKit OOM reload.
pub const UNRESIZED_FALLBACK_MAX_PIXELS: u64 = 12_000_000;

/// Timeout bounding a single `createImageBitmap` decode or canvas-rescale step so a hung
/// browser promise cannot hold [`FallbackGate`] or [`AvatarDownscaleQueue`] for the rest
/// of the session (`L1`, `images N2`).
pub const FALLBACK_DECODE_TIMEOUT: Duration = Duration::from_secs(20);

/// Overall per-job timeout around one `OsRequest::DownscaleAvatar` decode + canvas encode
/// so a hung browser decode never stalls subsequent avatars (`images N2`).
pub const AVATAR_DOWNSCALE_TIMEOUT: Duration = Duration::from_secs(20);

/// Maximum number of waiting jobs kept in [`AvatarDownscaleQueue`] (`images N1`).
#[cfg(any(target_family = "wasm", test))]
pub(crate) const MAX_PENDING_AVATAR_JOBS: usize = 16;

/// Maximum cumulative compressed byte size of waiting jobs kept in [`AvatarDownscaleQueue`]
/// (`images N1`). On wasm32 payloads are converted to JS `Blob`s on enqueue so waiting jobs
/// hold zero bytes in wasm linear memory while still keeping browser blob memory bounded.
#[cfg(any(target_family = "wasm", test))]
pub(crate) const MAX_PENDING_AVATAR_BYTES: usize = 4 * 1024 * 1024;

/// Valid 4×4 RGB PNG used to probe `createImageBitmap(Blob, { resizeWidth: 2 })` against
/// the real `Blob` source path (rather than a canvas source) once per page (`L2`).
pub const PROBE_PNG_4X4: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x08, 0x02, 0x00, 0x00, 0x00, 0x26, 0x93, 0x09,
    0x29, 0x00, 0x00, 0x00, 0x0E, 0x49, 0x44, 0x41, 0x54, 0x78, 0xDA, 0x63, 0x68, 0x40, 0x02, 0x0C,
    0xC4, 0x71, 0x00, 0x70, 0x52, 0x18, 0x01, 0x9E, 0xAE, 0xBE, 0x6F, 0x00, 0x00, 0x00, 0x00, 0x49,
    0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// Whether a picture with header-parsed dimensions `original` is small enough to decode
/// safely through the unresized `createImageBitmap(blob)` fallback path.
pub fn can_decode_unresized_fallback(original: (u32, u32)) -> bool {
    original.0 > 0
        && original.1 > 0
        && u64::from(original.0).saturating_mul(u64::from(original.1))
            <= UNRESIZED_FALLBACK_MAX_PIXELS
}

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

/// Returns `(max_blobs, max_bytes)` for [`AnimBlobCache`] on desktop or touch/coarse screens.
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

#[cfg(any(target_family = "wasm", test))]
pub(crate) struct DecodeJob {
    pub id: u64,
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub original: (u32, u32),
    pub target: (u32, u32),
    pub anim_id: Option<u64>,
}

#[cfg(any(target_family = "wasm", test))]
#[derive(Default)]
pub(crate) struct DecodeQueue {
    active: HashSet<u64>,
    cancelled: HashSet<u64>,
    pending: VecDeque<DecodeJob>,
    generation: u64,
    resize_supported: Option<bool>,
}

#[cfg(any(target_family = "wasm", test))]
impl DecodeQueue {
    pub(crate) fn enqueue(&mut self, job: DecodeJob) {
        self.cancelled.remove(&job.id);
        self.pending.push_back(job);
    }

    /// Records whether the browser honours `ImageBitmapOptions` resize. When `false`,
    /// concurrency drops to [`FALLBACK_CONCURRENT_DECODES`] (`1`).
    pub(crate) fn set_resize_supported(&mut self, supported: bool) {
        self.resize_supported = Some(supported);
    }

    fn concurrency_limit(&self) -> usize {
        if self.resize_supported == Some(false) {
            FALLBACK_CONCURRENT_DECODES
        } else {
            MAX_CONCURRENT_DECODES
        }
    }

    pub(crate) fn pop_ready(&mut self) -> Option<(u64, DecodeJob)> {
        if self.active.len() >= self.concurrency_limit() {
            return None;
        }
        let job = self.pending.pop_front()?;
        self.active.insert(job.id);
        Some((self.generation, job))
    }

    pub(crate) fn cancel(&mut self, ids: &[u64]) {
        if ids.is_empty() {
            return;
        }
        if !self.pending.is_empty() {
            self.pending.retain(|job| !ids.contains(&job.id));
        }
        for &id in ids {
            if self.active.contains(&id) {
                self.cancelled.insert(id);
            }
        }
    }

    pub(crate) fn finish_one(&mut self, id: u64) -> bool {
        self.active.remove(&id);
        self.cancelled.remove(&id)
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.cancelled.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

/// Queued browser avatar downscale / animation-freeze job (`OsRequest::DownscaleAvatar`).
/// Generic over payload `P` (`web_sys::Blob` on wasm32 so wasm bytes are dropped on
/// enqueue; `Vec<u8>` or `()` in native unit tests; `images N1`).
#[cfg(any(target_family = "wasm", test))]
pub(crate) struct AvatarDownscaleJob<P> {
    pub id: u64,
    pub payload: P,
    pub byte_len: usize,
    pub original: (u32, u32),
    pub crop: bool,
}

/// Strict concurrency-1, count- and byte-bounded queue for `OsRequest::DownscaleAvatar`
/// (`H1`, `images N1`) so a burst of un-thumbnailed or animated avatars decodes one at a
/// time, bounded in pending count/bytes, dropping stale/superseded jobs and stale results
/// after logout or stop.
#[cfg(any(target_family = "wasm", test))]
pub(crate) struct AvatarDownscaleQueue<P> {
    active: Option<u64>,
    pending: VecDeque<AvatarDownscaleJob<P>>,
    pending_bytes: usize,
    max_pending_jobs: usize,
    max_pending_bytes: usize,
    generation: u64,
}

#[cfg(any(target_family = "wasm", test))]
impl<P> Default for AvatarDownscaleQueue<P> {
    fn default() -> Self {
        Self::with_limits(MAX_PENDING_AVATAR_JOBS, MAX_PENDING_AVATAR_BYTES)
    }
}

#[cfg(any(target_family = "wasm", test))]
impl<P> AvatarDownscaleQueue<P> {
    pub(crate) fn with_limits(max_pending_jobs: usize, max_pending_bytes: usize) -> Self {
        Self {
            active: None,
            pending: VecDeque::new(),
            pending_bytes: 0,
            max_pending_jobs: max_pending_jobs.max(1),
            max_pending_bytes: max_pending_bytes.max(1),
            generation: 0,
        }
    }

    /// Whether a job of `byte_len` fits inside the pending count and byte caps (`images D`:
    /// lets the shell check capacity *before* allocating a JS `Blob` on overflow).
    pub(crate) fn can_admit(&self, byte_len: usize) -> bool {
        self.pending.len() < self.max_pending_jobs
            && self.pending_bytes.saturating_add(byte_len) <= self.max_pending_bytes
    }

    /// Enqueues `job` if within the pending count and byte caps; otherwise returns
    /// `Err(job.id)` so the caller answers the store with `AvatarScaleError::RetryLater`
    /// and backs off instead of growing unboundedly (`images N1`, `R3-2`).
    pub(crate) fn enqueue(&mut self, job: AvatarDownscaleJob<P>) -> Result<(), u64> {
        if !self.can_admit(job.byte_len) {
            return Err(job.id);
        }
        self.pending_bytes = self.pending_bytes.saturating_add(job.byte_len);
        self.pending.push_back(job);
        Ok(())
    }

    /// Drops any queued jobs for which `keep(id)` returns `false` (evicted or superseded
    /// in `ImageStore`), reclaiming their pending byte accounting immediately (`images N1`).
    pub(crate) fn prune(&mut self, mut keep: impl FnMut(u64) -> bool) {
        let mut kept = VecDeque::with_capacity(self.pending.len());
        let mut bytes = 0usize;
        for job in self.pending.drain(..) {
            if keep(job.id) {
                bytes = bytes.saturating_add(job.byte_len);
                kept.push_back(job);
            }
        }
        self.pending = kept;
        self.pending_bytes = bytes;
    }

    /// Pops the next queued job that still passes `keep(id)` when no job is active,
    /// discarding any stale/superseded jobs ahead of it (`images N1`).
    pub(crate) fn pop_ready_matching(
        &mut self,
        mut keep: impl FnMut(u64) -> bool,
    ) -> Option<(u64, AvatarDownscaleJob<P>)> {
        if self.active.is_some() {
            return None;
        }
        while let Some(job) = self.pending.pop_front() {
            self.pending_bytes = self.pending_bytes.saturating_sub(job.byte_len);
            if keep(job.id) {
                self.active = Some(job.id);
                return Some((self.generation, job));
            }
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn pop_ready(&mut self) -> Option<(u64, AvatarDownscaleJob<P>)> {
        self.pop_ready_matching(|_| true)
    }

    pub(crate) fn finish_one(&mut self, id: u64) {
        if self.active == Some(id) {
            self.active = None;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.pending_bytes = 0;
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    pub(crate) fn pending_len(&self) -> usize {
        self.pending.len()
    }

    #[cfg(test)]
    pub(crate) fn pending_bytes(&self) -> usize {
        self.pending_bytes
    }
}

/// Single-threaded cancel-safe serialization gate for unresized fallback decodes on
/// browsers lacking `ImageBitmapOptions` resize support (Safari < 17).
#[cfg(any(target_family = "wasm", test))]
#[derive(Default)]
pub(crate) struct FallbackGate {
    busy: Cell<bool>,
    waiters: RefCell<VecDeque<Waker>>,
}

#[cfg(any(target_family = "wasm", test))]
pub(crate) struct FallbackGuard(Rc<FallbackGate>);

#[cfg(any(target_family = "wasm", test))]
impl Drop for FallbackGuard {
    fn drop(&mut self) {
        self.0.busy.set(false);
        for waker in self.0.waiters.borrow_mut().drain(..) {
            waker.wake();
        }
    }
}

#[cfg(any(target_family = "wasm", test))]
pub(crate) struct FallbackAcquire(Rc<FallbackGate>);

#[cfg(any(target_family = "wasm", test))]
impl Future for FallbackAcquire {
    type Output = FallbackGuard;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if !self.0.busy.replace(true) {
            Poll::Ready(FallbackGuard(Rc::clone(&self.0)))
        } else {
            self.0.waiters.borrow_mut().push_back(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// Acquires `gate`, starts `make_deadline()` *after* acquiring (`R3-5`), checks it before
/// invoking `make_work()` so an expired waiter never starts an unresized full-size decode,
/// and races `make_work()` against that deadline. On timeout, drops `make_work()`'s future
/// and releases `FallbackGuard` immediately so the next queued fallback decode proceeds
/// (`L1`). On `Ok`, returns the guard alongside the value so the caller keeps the gate
/// held until canvas rescaling closes the full-size bitmap.
#[cfg(any(target_family = "wasm", test))]
pub(crate) async fn run_guarded_fallback_with<T, E, D, W>(
    gate: &Rc<FallbackGate>,
    make_deadline: impl FnOnce() -> D,
    make_work: impl FnOnce() -> W,
    mut on_timeout: impl FnMut() -> E,
) -> Result<(FallbackGuard, T), E>
where
    D: Future<Output = ()>,
    W: Future<Output = Result<T, E>>,
{
    let guard = FallbackAcquire(Rc::clone(gate)).await;
    let mut deadline = std::pin::pin!(make_deadline());
    let expired =
        std::future::poll_fn(|cx| Poll::Ready(deadline.as_mut().poll(cx).is_ready())).await;
    if expired {
        return Err(on_timeout());
    }
    let mut work = std::pin::pin!(make_work());
    let value = std::future::poll_fn(|cx| {
        if let Poll::Ready(res) = work.as_mut().poll(cx) {
            return Poll::Ready(res);
        }
        if deadline.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(on_timeout()));
        }
        Poll::Pending
    })
    .await?;
    Ok((guard, value))
}

/// Single-threaded one-shot hand-off for a `createImageBitmap` result that closes any
/// late-resolving bitmap immediately if the receiver timed out or was dropped (`L1`, `N2`).
#[cfg(any(target_family = "wasm", test))]
struct BitmapHandoffState<B> {
    value: Option<Result<B, ()>>,
    waker: Option<Waker>,
    cancelled: bool,
    close: fn(B),
}

#[cfg(any(target_family = "wasm", test))]
struct BitmapSender<B>(Rc<RefCell<BitmapHandoffState<B>>>);

#[cfg(any(target_family = "wasm", test))]
struct BitmapReceiver<B>(Rc<RefCell<BitmapHandoffState<B>>>);

#[cfg(any(target_family = "wasm", test))]
fn bitmap_handoff<B>(close: fn(B)) -> (BitmapSender<B>, BitmapReceiver<B>) {
    let state = Rc::new(RefCell::new(BitmapHandoffState {
        value: None,
        waker: None,
        cancelled: false,
        close,
    }));
    (BitmapSender(Rc::clone(&state)), BitmapReceiver(state))
}

#[cfg(any(target_family = "wasm", test))]
impl<B> BitmapSender<B> {
    fn deliver(self, result: Result<B, ()>) {
        let mut state = self.0.borrow_mut();
        if state.cancelled {
            let close = state.close;
            drop(state);
            if let Ok(late) = result {
                close(late);
            }
            return;
        }
        state.value = Some(result);
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }
}

#[cfg(any(target_family = "wasm", test))]
impl<B> Future for BitmapReceiver<B> {
    type Output = Result<B, ()>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.0.borrow_mut();
        if let Some(result) = state.value.take() {
            Poll::Ready(result)
        } else {
            state.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

#[cfg(any(target_family = "wasm", test))]
impl<B> Drop for BitmapReceiver<B> {
    fn drop(&mut self) {
        let mut state = self.0.borrow_mut();
        state.cancelled = true;
        let leftover = state.value.take();
        let close = state.close;
        drop(state);
        if let Some(Ok(bitmap)) = leftover {
            close(bitmap);
        }
    }
}

/// Typed error returned by `decode_blob_bitmap` so callers classify timeouts and
/// transient canvas failures without matching error strings.
#[cfg(any(target_family = "wasm", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeBlobError {
    TimedOut,
    TransientCanvas,
    TooLarge,
    Damaged,
    Failed,
}

#[cfg(any(target_family = "wasm", test))]
impl DecodeBlobError {
    #[cfg(target_family = "wasm")]
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::TimedOut => "took too long to load",
            Self::TransientCanvas | Self::Failed => "could not be loaded",
            Self::TooLarge => "too large to display in this browser",
            Self::Damaged => "the file is damaged",
        }
    }

    pub(crate) fn into_avatar_scale_error(self) -> matrix_rat_engine::engine::AvatarScaleError {
        use matrix_rat_engine::engine::AvatarScaleError;
        match self {
            Self::TimedOut => AvatarScaleError::TimedOut,
            Self::TransientCanvas => AvatarScaleError::RetryLater,
            Self::TooLarge | Self::Damaged | Self::Failed => AvatarScaleError::Failed,
        }
    }
}

/// Prunes stale pending avatar downscale jobs, checks capacity *before* invoking
/// `make_payload` (so overflowing jobs never allocate a JS `Blob`), and enqueues the job
/// or returns `AvatarScaleError::RetryLater`.
#[cfg(any(target_family = "wasm", test))]
pub(crate) fn enqueue_avatar_job<P>(
    queue: &mut AvatarDownscaleQueue<P>,
    id: u64,
    byte_len: usize,
    original: (u32, u32),
    crop: bool,
    is_pending: impl FnMut(u64) -> bool,
    make_payload: impl FnOnce() -> Option<P>,
) -> Result<(), matrix_rat_engine::engine::AvatarScaleError> {
    use matrix_rat_engine::engine::AvatarScaleError;
    queue.prune(is_pending);
    if !queue.can_admit(byte_len) {
        return Err(AvatarScaleError::RetryLater);
    }
    let payload = make_payload().ok_or(AvatarScaleError::RetryLater)?;
    queue
        .enqueue(AvatarDownscaleJob {
            id,
            payload,
            byte_len,
            original,
            crop,
        })
        .map_err(|_| AvatarScaleError::RetryLater)
}

/// Races an avatar downscale job against `deadline`, mapping a firing deadline to
/// `AvatarScaleError::TimedOut` so the store caps timeout retries per session.
#[cfg(any(target_family = "wasm", test))]
pub(crate) async fn run_avatar_downscale_with_deadline<W, D>(
    work: W,
    deadline: D,
) -> Result<(Vec<u8>, &'static str), matrix_rat_engine::engine::AvatarScaleError>
where
    W: Future<
        Output = Result<(Vec<u8>, &'static str), matrix_rat_engine::engine::AvatarScaleError>,
    >,
    D: Future<Output = ()>,
{
    let mut work = std::pin::pin!(work);
    let mut deadline = std::pin::pin!(deadline);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(res) = work.as_mut().poll(cx) {
            return Poll::Ready(res);
        }
        if deadline.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(matrix_rat_engine::engine::AvatarScaleError::TimedOut));
        }
        Poll::Pending
    })
    .await
}

/// Decides how `decode_blob_bitmap` updates the cached `resize_supported` flag after an
/// `ImageBitmapOptions` decode:
/// - a decode error on one corrupt or unsupported file (e.g. HEIC on Chrome) returns
///   `Err` and never flips `resize_supported` to `false`;
/// - a succeeded decode whose output ignored resize options flips `resize_supported` to
///   `false` for future decodes while returning the bitmap to be canvas-rescaled.
pub fn handle_options_decode_outcome<T, E>(
    result: Result<((u32, u32), T), E>,
    original: (u32, u32),
    target: (u32, u32),
    resize_supported: &mut bool,
) -> Result<T, E> {
    let (actual, bitmap) = result?;
    if options_resize_was_ignored(actual, original, target) {
        *resize_supported = false;
    }
    Ok(bitmap)
}

/// Detects whether a browser silently ignored `ImageBitmapOptions` resize on a `Blob` (`L2`).
///
/// Accounts for EXIF 90° orientation swaps (where `actual` may swap width and height
/// relative to `original`), while catching both standard unresized outputs
/// (`actual == original` with the constrained axis above requested) and any output where
/// both axes still exceed the requested single-axis ceiling.
pub fn options_resize_was_ignored(
    actual: (u32, u32),
    original: (u32, u32),
    target: (u32, u32),
) -> bool {
    let axis = single_axis_resize(target);
    let limit = match axis {
        ResizeAxis::Width(w) | ResizeAxis::Height(w) => w.saturating_add(2),
    };
    if actual.0 > limit && actual.1 > limit {
        return true;
    }
    let matches_original = actual == original && original.0 > 0 && original.1 > 0;
    if matches_original {
        return match axis {
            ResizeAxis::Width(_) => actual.0 > limit,
            ResizeAxis::Height(_) => actual.1 > limit,
        };
    }
    false
}

/// Single-axis resize instruction passed to `ImageBitmapOptions` so `createImageBitmap`
/// preserves aspect ratio even if EXIF orientation swaps width and height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeAxis {
    Width(u32),
    Height(u32),
}

/// Chooses the single dominant resize axis for `createImageBitmap(..., opts)`.
pub fn single_axis_resize(target: (u32, u32)) -> ResizeAxis {
    let (w, h) = (target.0.max(1), target.1.max(1));
    if w >= h {
        ResizeAxis::Width(w)
    } else {
        ResizeAxis::Height(h)
    }
}

/// Whether a decoded bitmap `(bw, bh)` exceeds `target` on either axis (e.g. Safari < 17
/// ignoring `ImageBitmapOptions`, or an EXIF-rotated image whose axes swapped).
pub fn needs_rescale(actual: (u32, u32), target: (u32, u32)) -> bool {
    actual.0 > target.0.max(1) || actual.1 > target.1.max(1)
}

/// Computes the exact aspect-preserving dimensions fitting `actual` inside `target`.
pub fn rescale_size(actual: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    fit_within(actual, target)
}

/// Scales `(src_w, src_h)` to fit within `max_side × max_side` while preserving aspect
/// ratio and never upscaling smaller images.
pub fn fit_dimensions(src_w: u32, src_h: u32, max_side: u32) -> (u32, u32) {
    let cap = max_side.max(1);
    if src_w == 0 || src_h == 0 {
        return (1, 1);
    }
    if src_w <= cap && src_h <= cap {
        return (src_w, src_h);
    }
    fit_within((src_w, src_h), (cap, cap))
}

#[cfg(target_family = "wasm")]
mod dom_impl {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::time::Duration;

    use matrix_rat_engine::engine::{Instant, sleep_until, timeout};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{
        Blob, CanvasRenderingContext2d, HtmlCanvasElement, ImageBitmap, ImageBitmapOptions,
        ResizeQuality, Window,
    };

    use super::{
        DecodeBlobError, FALLBACK_DECODE_TIMEOUT, FallbackGate, FallbackGuard, PROBE_PNG_4X4,
        ResizeAxis, bitmap_handoff, can_decode_unresized_fallback, handle_options_decode_outcome,
        needs_rescale, rescale_size, run_guarded_fallback_with, single_axis_resize,
    };
    use crate::audio_dom::blob_from_bytes;
    use crate::dom;

    fn close_bitmap(bitmap: ImageBitmap) {
        bitmap.close();
    }

    /// Awaits a `Promise<ImageBitmap>` in a background task wired to [`bitmap_handoff`] so
    /// if the caller times out or is dropped first, any late-resolving `ImageBitmap` is
    /// `.close()`d immediately instead of waiting for GC (`L1`, `images N2`).
    fn watch_image_bitmap(promise: js_sys::Promise) -> super::BitmapReceiver<ImageBitmap> {
        let (tx, rx) = bitmap_handoff(close_bitmap);
        wasm_bindgen_futures::spawn_local(async move {
            let res = JsFuture::from(promise)
                .await
                .ok()
                .and_then(|val| val.dyn_into::<ImageBitmap>().ok())
                .ok_or(());
            tx.deliver(res);
        });
        rx
    }

    pub(crate) async fn await_image_bitmap_opt(
        promise: js_sys::Promise,
        limit: Duration,
    ) -> Option<ImageBitmap> {
        await_image_bitmap(promise, limit).await.ok()
    }

    async fn await_image_bitmap(
        promise: js_sys::Promise,
        limit: Duration,
    ) -> Result<ImageBitmap, DecodeBlobError> {
        let rx = watch_image_bitmap(promise);
        match timeout(limit, rx).await {
            Ok(Ok(bitmap)) => Ok(bitmap),
            Ok(Err(())) => Err(DecodeBlobError::Failed),
            Err(_) => Err(DecodeBlobError::TimedOut),
        }
    }

    thread_local! {
        static RESIZE_SUPPORTED: Cell<Option<bool>> = const { Cell::new(None) };
        static FALLBACK_GATE: Rc<FallbackGate> = Rc::new(FallbackGate::default());
    }

    /// Cached outcome of the one-time `ImageBitmapOptions` resize capability probe.
    pub(crate) fn resize_supported() -> Option<bool> {
        RESIZE_SUPPORTED.with(Cell::get)
    }

    fn record_resize_supported(supported: bool) {
        RESIZE_SUPPORTED.with(|slot| slot.set(Some(supported)));
    }

    /// Probes once per page whether `createImageBitmap(blob, { resizeWidth: 2 })` actually
    /// resizes a tiny 4×4 PNG `Blob` to 2 px wide, exercising the exact `Blob` overload
    /// used by real decodes (`L2`) and catching both Safari < 17 rejecting options and
    /// older WebKit silently ignoring them before any large photo is decoded.
    async fn probe_resize_support(window: &Window) -> bool {
        if let Some(known) = resize_supported() {
            return known;
        }
        let supported = async {
            let blob = blob_from_bytes(PROBE_PNG_4X4, "image/png")?;
            let opts = ImageBitmapOptions::new();
            opts.set_resize_width(2);
            let promise = window
                .create_image_bitmap_with_blob_and_image_bitmap_options(&blob, &opts)
                .ok()?;
            let result = timeout(Duration::from_secs(5), JsFuture::from(promise))
                .await
                .ok()?
                .ok()?;
            let bitmap = result.dyn_into::<ImageBitmap>().ok()?;
            let resized = bitmap.width() == 2;
            bitmap.close();
            Some(resized)
        }
        .await
        .unwrap_or(false);
        record_resize_supported(supported);
        supported
    }

    #[derive(Default)]
    pub(crate) struct BitmapStore {
        bitmaps: HashMap<u64, ImageBitmap>,
        anim_blobs: super::AnimBlobCache<Blob>,
        scratch: Option<HtmlCanvasElement>,
    }

    impl BitmapStore {
        pub(crate) fn get(&self, id: u64) -> Option<&ImageBitmap> {
            self.bitmaps.get(&id)
        }

        pub(crate) fn anim_blob(&self, anim_id: u64) -> Option<&Blob> {
            self.anim_blobs.get(anim_id)
        }

        pub(crate) fn has_anim_blob(&self, anim_id: u64) -> bool {
            self.anim_blobs.contains(anim_id)
        }

        pub(crate) fn anim_rev(&self) -> u64 {
            self.anim_blobs.rev()
        }

        pub(crate) fn set_pinned_anims(&mut self, anim_ids: &[u64]) {
            self.anim_blobs.set_pinned(anim_ids);
        }

        pub(crate) fn remove_anim_blob(&mut self, anim_id: u64) {
            self.anim_blobs.remove(&[anim_id]);
        }

        pub(crate) fn set_anim_limits(&mut self, coarse: bool) -> Vec<u64> {
            let (max_blobs, max_bytes) = super::anim_cache_limits(coarse);
            self.anim_blobs.set_limits(max_blobs, max_bytes)
        }

        pub(crate) fn insert_anim_blob(
            &mut self,
            anim_id: u64,
            blob: Blob,
            byte_len: usize,
        ) -> super::AnimInsertOutcome {
            self.anim_blobs.insert(anim_id, blob, byte_len)
        }

        pub(crate) fn insert(&mut self, id: u64, bitmap: ImageBitmap) {
            if let Some(old) = self.bitmaps.insert(id, bitmap) {
                old.close();
            }
        }

        pub(crate) fn sample_rgba(
            &mut self,
            id: u64,
            max: (u32, u32),
        ) -> Option<(u32, u32, Vec<u8>)> {
            let bitmap = self.bitmaps.get(&id)?;
            let (bw, bh) = (bitmap.width(), bitmap.height());
            if bw == 0 || bh == 0 {
                return None;
            }
            let (sw, sh) = rescale_size((bw, bh), max);
            let canvas = match self.scratch.as_ref() {
                Some(el) => el,
                None => {
                    let doc = dom::document()?;
                    let el: HtmlCanvasElement =
                        doc.create_element("canvas").ok()?.dyn_into().ok()?;
                    self.scratch.insert(el)
                }
            };
            canvas.set_width(sw);
            canvas.set_height(sh);
            let sampled = (|| -> Option<(u32, u32, Vec<u8>)> {
                let ctx_opts = js_sys::Object::new();
                let _ = js_sys::Reflect::set(
                    &ctx_opts,
                    &JsValue::from_str("willReadFrequently"),
                    &JsValue::TRUE,
                );
                let ctx: CanvasRenderingContext2d = canvas
                    .get_context_with_context_options("2d", &ctx_opts)
                    .ok()??
                    .dyn_into()
                    .ok()?;
                ctx.clear_rect(0.0, 0.0, f64::from(sw), f64::from(sh));
                ctx.set_image_smoothing_enabled(true);
                let _ = js_sys::Reflect::set(
                    ctx.as_ref(),
                    &JsValue::from_str("imageSmoothingQuality"),
                    &JsValue::from_str("high"),
                );
                ctx.draw_image_with_image_bitmap_and_dw_and_dh(
                    bitmap,
                    0.0,
                    0.0,
                    f64::from(sw),
                    f64::from(sh),
                )
                .ok()?;
                let img = ctx
                    .get_image_data(0.0, 0.0, f64::from(sw), f64::from(sh))
                    .ok()?;
                Some((sw, sh, img.data().0))
            })();
            // Immediately drop the temporary 2D canvas backing buffer.
            canvas.set_width(0);
            canvas.set_height(0);
            sampled
        }

        pub(crate) fn release(&mut self, ids: &[u64]) {
            for id in ids {
                if let Some(bitmap) = self.bitmaps.remove(id) {
                    bitmap.close();
                }
            }
        }

        pub(crate) fn clear(&mut self) {
            self.anim_blobs.clear();
            for (_, bitmap) in self.bitmaps.drain() {
                bitmap.close();
            }
            if let Some(scratch) = self.scratch.take() {
                scratch.set_width(0);
                scratch.set_height(0);
            }
        }
    }

    pub(crate) async fn decode_bitmap_keeping_blob(
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
        target: (u32, u32),
        keep_anim: bool,
    ) -> Result<(ImageBitmap, Option<(Blob, usize)>), String> {
        let byte_len = bytes.len();
        let blob = make_blob(&bytes, mime)?;
        drop(bytes);
        let bitmap = decode_blob_bitmap(&blob, original, target)
            .await
            .map_err(|err| err.message().to_owned())?;
        let kept = keep_anim.then_some((blob, byte_len));
        Ok((bitmap, kept))
    }

    /// [`decode_bitmap`] for a `Blob` the page holds already (a picked `File`): nothing of
    /// it passes through wasm memory, and the browser reads it where it keeps it.
    pub(crate) async fn decode_blob_bitmap(
        blob: &Blob,
        original: (u32, u32),
        target: (u32, u32),
    ) -> Result<ImageBitmap, DecodeBlobError> {
        let window = dom::window().ok_or(DecodeBlobError::Failed)?;
        let resize_ok = probe_resize_support(&window).await;
        let (_fallback_guard, bitmap) = if resize_ok {
            // Trust the Blob capability probe: a decode error on one corrupt or unsupported
            // file (e.g. HEIC on Chrome) must not flip the page into fallback mode or retry
            // unresized; only a silently ignored resize flips it.
            let decoded = decode_blob_with_options(&window, blob, target)
                .await
                .map(|bmp| ((bmp.width(), bmp.height()), bmp));
            let mut still_supported = true;
            let bitmap =
                handle_options_decode_outcome(decoded, original, target, &mut still_supported)?;
            if !still_supported {
                record_resize_supported(false);
            }
            (None, bitmap)
        } else {
            decode_blob_unresized_guarded(&window, blob, original).await?
        };
        let (bw, bh) = (bitmap.width(), bitmap.height());
        if bw == 0 || bh == 0 {
            bitmap.close();
            return Err(DecodeBlobError::Damaged);
        }
        if needs_rescale((bw, bh), target) {
            let scaled = rescale_size((bw, bh), target);
            return rescale_bitmap_via_canvas(&window, bitmap, scaled).await;
        }
        Ok(bitmap)
    }

    pub(crate) fn make_blob(bytes: &[u8], mime: &'static str) -> Result<Blob, String> {
        blob_from_bytes(bytes, mime).ok_or_else(|| "could not be loaded".to_owned())
    }

    async fn decode_blob_with_options(
        window: &Window,
        blob: &Blob,
        target: (u32, u32),
    ) -> Result<ImageBitmap, DecodeBlobError> {
        let opts = ImageBitmapOptions::new();
        opts.set_resize_quality(ResizeQuality::High);
        match single_axis_resize(target) {
            ResizeAxis::Width(w) => opts.set_resize_width(w),
            ResizeAxis::Height(h) => opts.set_resize_height(h),
        }
        let promise = window
            .create_image_bitmap_with_blob_and_image_bitmap_options(blob, &opts)
            .map_err(|_| DecodeBlobError::Failed)?;
        await_image_bitmap(promise, FALLBACK_DECODE_TIMEOUT).await
    }

    /// Fallback for browsers lacking `ImageBitmapOptions` resize support (Safari < 17):
    /// refuses images larger than [`UNRESIZED_FALLBACK_MAX_PIXELS`] (12 MP) before
    /// decoding and serializes fallback decodes one at a time until canvas rescaling
    /// closes the full-size bitmap.
    ///
    /// Bounded by [`FALLBACK_DECODE_TIMEOUT`] so a hung `createImageBitmap` promise cannot
    /// lock [`FallbackGate`] for the session, and closes any late-resolving bitmap
    /// immediately via [`watch_image_bitmap`] so it does not sit waiting for GC.
    async fn decode_blob_unresized_guarded(
        window: &Window,
        blob: &Blob,
        original: (u32, u32),
    ) -> Result<(Option<FallbackGuard>, ImageBitmap), DecodeBlobError> {
        if !can_decode_unresized_fallback(original) {
            return Err(DecodeBlobError::TooLarge);
        }
        let gate = FALLBACK_GATE.with(Rc::clone);
        let (guard, bitmap) = run_guarded_fallback_with(
            &gate,
            || sleep_until(Instant::now() + FALLBACK_DECODE_TIMEOUT),
            || async {
                let promise = window
                    .create_image_bitmap_with_blob(blob)
                    .map_err(|_| DecodeBlobError::Failed)?;
                watch_image_bitmap(promise)
                    .await
                    .map_err(|()| DecodeBlobError::Failed)
            },
            || DecodeBlobError::TimedOut,
        )
        .await?;
        Ok((Some(guard), bitmap))
    }

    /// The oversized bitmap and the canvas it is drawn smaller on: closed and emptied on
    /// every way out, a dropped future's too (an upload's small version is made under a
    /// timeout).
    struct Scratch {
        source: ImageBitmap,
        canvas: Option<HtmlCanvasElement>,
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            self.source.close();
            if let Some(canvas) = &self.canvas {
                canvas.set_width(0);
                canvas.set_height(0);
            }
        }
    }

    /// Decodes an oversized (`> 512×512`), padded (`> 64 KiB`), or animated avatar/emote
    /// `Blob` via [`decode_blob_bitmap`] (zero wasm bytes held while queued; `images N1`),
    /// either center-cropping square to `96×96` (`crop = true`, avatars) or scaling to fit
    /// within `128×128` preserving aspect ratio (`crop = false`, custom emoji), and
    /// encodes compact static PNG bytes.
    pub(crate) async fn downscale_avatar_blob(
        blob: Blob,
        original: (u32, u32),
        crop: bool,
    ) -> Result<(Vec<u8>, &'static str), matrix_rat_engine::engine::AvatarScaleError> {
        use matrix_rat_engine::engine::AvatarScaleError;
        const AVATAR_SIDE: u32 = 96;
        const EMOTE_SIDE: u32 = 128;
        let decode_max = if crop {
            AVATAR_SIDE * 2
        } else {
            EMOTE_SIDE * 2
        };
        let bitmap = decode_blob_bitmap(&blob, original, (decode_max, decode_max))
            .await
            .map_err(DecodeBlobError::into_avatar_scale_error)?;
        drop(blob);
        let mut scratch = Scratch {
            source: bitmap,
            canvas: None,
        };
        let (bw, bh) = (scratch.source.width(), scratch.source.height());
        if bw == 0 || bh == 0 {
            return Err(AvatarScaleError::Failed);
        }
        let (sx, sy, sw, sh, dw, dh) = if crop {
            let side = bw.min(bh);
            let out = side.clamp(1, AVATAR_SIDE);
            ((bw - side) / 2, (bh - side) / 2, side, side, out, out)
        } else {
            let (out_w, out_h) = super::fit_dimensions(bw, bh, EMOTE_SIDE);
            (0, 0, bw, bh, out_w, out_h)
        };
        let canvas = dom::document()
            .and_then(|doc| doc.create_element("canvas").ok())
            .and_then(|el| el.dyn_into::<HtmlCanvasElement>().ok())
            .ok_or(AvatarScaleError::RetryLater)?;
        scratch.canvas = Some(canvas.clone());
        canvas.set_width(dw);
        canvas.set_height(dh);
        let drew = (|| -> Option<()> {
            let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
            ctx.set_image_smoothing_enabled(true);
            let _ = js_sys::Reflect::set(
                ctx.as_ref(),
                &JsValue::from_str("imageSmoothingQuality"),
                &JsValue::from_str("high"),
            );
            ctx.draw_image_with_image_bitmap_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
                &scratch.source,
                f64::from(sx),
                f64::from(sy),
                f64::from(sw),
                f64::from(sh),
                0.0,
                0.0,
                f64::from(dw),
                f64::from(dh),
            )
            .ok()
        })();
        if drew.is_none() {
            return Err(AvatarScaleError::RetryLater);
        }
        let deadline =
            matrix_rat_engine::engine::Instant::now() + std::time::Duration::from_secs(10);
        let encoded = crate::encode_dom::canvas_to_bytes(&canvas, "image/png", 0.9, deadline)
            .await
            .ok_or(AvatarScaleError::RetryLater)?;
        drop(scratch);
        Ok((encoded, "image/png"))
    }

    async fn rescale_bitmap_via_canvas(
        window: &Window,
        source: ImageBitmap,
        (rw, rh): (u32, u32),
    ) -> Result<ImageBitmap, DecodeBlobError> {
        let mut scratch = Scratch {
            source,
            canvas: None,
        };
        let canvas = dom::document()
            .and_then(|doc| doc.create_element("canvas").ok())
            .and_then(|el| el.dyn_into::<HtmlCanvasElement>().ok())
            .ok_or(DecodeBlobError::TransientCanvas)?;
        scratch.canvas = Some(canvas.clone());
        canvas.set_width(rw);
        canvas.set_height(rh);
        let drew = (|| -> Option<()> {
            let ctx: CanvasRenderingContext2d = canvas.get_context("2d").ok()??.dyn_into().ok()?;
            ctx.set_image_smoothing_enabled(true);
            let _ = js_sys::Reflect::set(
                ctx.as_ref(),
                &JsValue::from_str("imageSmoothingQuality"),
                &JsValue::from_str("high"),
            );
            ctx.draw_image_with_image_bitmap_and_dw_and_dh(
                &scratch.source,
                0.0,
                0.0,
                f64::from(rw),
                f64::from(rh),
            )
            .ok()
        })();
        if drew.is_none() {
            return Err(DecodeBlobError::TransientCanvas);
        }
        let bitmap_res = match window.create_image_bitmap_with_html_canvas_element(&canvas) {
            Ok(promise) => await_image_bitmap(promise, FALLBACK_DECODE_TIMEOUT).await,
            Err(_) => Err(DecodeBlobError::TransientCanvas),
        };
        // Close the oversized source bitmap and zero the temporary canvas only after
        // `createImageBitmap(&canvas)` finishes reading it (or times out).
        drop(scratch);
        let bitmap = bitmap_res?;
        if bitmap.width() == 0 || bitmap.height() == 0 {
            bitmap.close();
            return Err(DecodeBlobError::Damaged);
        }
        Ok(bitmap)
    }
}

#[cfg(target_family = "wasm")]
pub(crate) use dom_impl::{
    BitmapStore, await_image_bitmap_opt, decode_bitmap_keeping_blob, decode_blob_bitmap,
    downscale_avatar_blob, make_blob, resize_supported,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_axis_resize_picks_dominant_dimension() {
        assert_eq!(single_axis_resize((160, 120)), ResizeAxis::Width(160));
        assert_eq!(single_axis_resize((90, 120)), ResizeAxis::Height(120));
        assert_eq!(single_axis_resize((120, 120)), ResizeAxis::Width(120));
        assert_eq!(single_axis_resize((0, 0)), ResizeAxis::Width(1));
    }

    #[test]
    fn rescale_check_catches_safari_fallback_and_exif_swapped_axes() {
        // Exact match or smaller needs no rescale.
        assert!(!needs_rescale((160, 120), (160, 120)));
        assert!(!needs_rescale((80, 60), (160, 120)));

        // Safari < 17 returned unresized 4032x3024 -> needs rescale to 160x120.
        assert!(needs_rescale((4032, 3024), (160, 120)));
        assert_eq!(rescale_size((4032, 3024), (160, 120)), (160, 120));

        // EXIF-rotated WebP/HEIC produced 480x960 for target (480, 240) -> rescales to (120, 240).
        assert!(needs_rescale((480, 960), (480, 240)));
        assert_eq!(rescale_size((480, 960), (480, 240)), (120, 240));
    }

    #[test]
    fn fit_dimensions_preserves_aspect_ratio_without_upscaling() {
        assert_eq!(fit_dimensions(200, 100, 128), (128, 64));
        assert_eq!(fit_dimensions(100, 200, 128), (64, 128));
        assert_eq!(fit_dimensions(64, 32, 128), (64, 32));
        assert_eq!(fit_dimensions(128, 128, 128), (128, 128));
        assert_eq!(fit_dimensions(0, 100, 128), (1, 1));
    }

    #[test]
    fn decode_queue_cancel_prunes_pending_and_marks_active() {
        let mut queue = DecodeQueue::default();
        for id in [1, 2, 3, 4] {
            queue.enqueue(DecodeJob {
                id,
                bytes: vec![id as u8],
                mime: "image/png",
                original: (640, 480),
                target: (100, 100),
                anim_id: None,
            });
        }
        // Pop 1 and 2 (active limit = 2).
        let (_, j1) = queue.pop_ready().unwrap();
        let (_, j2) = queue.pop_ready().unwrap();
        assert_eq!((j1.id, j2.id), (1, 2));
        assert!(queue.pop_ready().is_none());

        // Cancel pending job 3 and in-flight job 2.
        queue.cancel(&[2, 3]);
        assert!(queue.finish_one(2)); // was cancelled while active
        assert!(!queue.finish_one(1)); // completed normally

        // Next ready job is 4 (3 was pruned before decode).
        let (gen0, j4) = queue.pop_ready().unwrap();
        assert_eq!(j4.id, 4);
        assert_eq!(
            (
                j4.bytes.as_slice(),
                j4.mime,
                j4.original,
                j4.target,
                j4.anim_id
            ),
            (&[4][..], "image/png", (640, 480), (100, 100), None)
        );
        assert!(queue.pop_ready().is_none());

        // `clear()` drops queued jobs and bumps generation so in-flight completions are ignored.
        queue.enqueue(DecodeJob {
            id: 5,
            bytes: vec![5],
            mime: "image/png",
            original: (640, 480),
            target: (100, 100),
            anim_id: None,
        });
        queue.clear();
        assert_ne!(queue.generation(), gen0);
        assert!(queue.pop_ready().is_none());
    }

    #[test]
    fn unresized_fallback_caps_pixels_and_serializes_queue() {
        // Up to 12 MP is allowed on Safari < 17 unresized fallback; 48 MP and 0 are refused.
        assert!(can_decode_unresized_fallback((4000, 3000)));
        assert!(!can_decode_unresized_fallback((4001, 3000)));
        assert!(!can_decode_unresized_fallback((8064, 6048)));
        assert!(!can_decode_unresized_fallback((0, 100)));
        assert!(!can_decode_unresized_fallback((100, 0)));

        // When resize support is reported false, queue concurrency drops from 2 to 1.
        let mut queue = DecodeQueue::default();
        queue.set_resize_supported(false);
        for id in [10, 11] {
            queue.enqueue(DecodeJob {
                id,
                bytes: vec![id as u8],
                mime: "image/jpeg",
                original: (2000, 1500),
                target: (160, 120),
                anim_id: None,
            });
        }
        let (_, first) = queue.pop_ready().expect("first job starts");
        assert_eq!(first.id, 10);
        assert!(
            queue.pop_ready().is_none(),
            "second fallback decode must wait while first is active"
        );
        assert!(!queue.finish_one(10));
        let (_, second) = queue
            .pop_ready()
            .expect("second starts once first finishes");
        assert_eq!(second.id, 11);
    }

    #[test]
    fn avatar_downscale_queue_enforces_concurrency_one_caps_and_stale_cancellation() {
        let mut queue: AvatarDownscaleQueue<Vec<u8>> = AvatarDownscaleQueue::default();
        for id in [1, 2, 3] {
            queue
                .enqueue(AvatarDownscaleJob {
                    id,
                    payload: vec![id as u8; 1024],
                    byte_len: 1024,
                    original: (1024, 1024),
                    crop: true,
                })
                .expect("under cap");
        }
        assert_eq!(queue.pending_len(), 3);
        assert_eq!(queue.pending_bytes(), 3 * 1024);

        // Only 1 job may run at a time even when multiple avatars arrive at once (H1).
        let (gen0, first) = queue.pop_ready().expect("first downscale starts");
        assert_eq!(first.id, 1);
        assert_eq!(queue.pending_len(), 2);
        assert_eq!(queue.pending_bytes(), 2 * 1024);
        assert!(
            queue.pop_ready().is_none(),
            "second avatar downscale must wait until first completes"
        );
        // Clearing bumps generation and drops queued work + byte accounting while keeping
        // `active` locked until the in-flight promise settles.
        queue.clear();
        assert_ne!(queue.generation(), gen0);
        assert_eq!(queue.pending_len(), 0);
        assert_eq!(queue.pending_bytes(), 0);
        queue
            .enqueue(AvatarDownscaleJob {
                id: 4,
                payload: vec![4; 64],
                byte_len: 64,
                original: (96, 96),
                crop: false,
            })
            .unwrap();
        assert!(queue.pop_ready().is_none());
        queue.finish_one(1);
        let (gen1, fourth) = queue.pop_ready().expect("new job starts after finish");
        assert_eq!(gen1, queue.generation());
        assert_eq!(fourth.id, 4);
        assert_eq!(
            (
                fourth.payload.len(),
                fourth.byte_len,
                fourth.original,
                fourth.crop
            ),
            (64, 64, (96, 96), false)
        );
        queue.finish_one(4);

        // N1: Byte cap (4 MiB) rejects overflow and returns rejected ids cleanly.
        let mut by_bytes: AvatarDownscaleQueue<()> = AvatarDownscaleQueue::default();
        let one_mib = 1024 * 1024;
        let mut rejected = Vec::new();
        for id in 1..=10u64 {
            if let Err(rej) = by_bytes.enqueue(AvatarDownscaleJob {
                id,
                payload: (),
                byte_len: one_mib,
                original: (1024, 1024),
                crop: true,
            }) {
                rejected.push(rej);
            }
        }
        assert_eq!(by_bytes.pending_len(), 4);
        assert_eq!(by_bytes.pending_bytes(), MAX_PENDING_AVATAR_BYTES);
        assert_eq!(rejected, vec![5, 6, 7, 8, 9, 10]);

        // N1: Count cap (16 jobs) rejects overflow even for tiny payloads.
        let mut by_count: AvatarDownscaleQueue<()> = AvatarDownscaleQueue::default();
        let mut rejected_count = Vec::new();
        for id in 1..=20u64 {
            if let Err(rej) = by_count.enqueue(AvatarDownscaleJob {
                id,
                payload: (),
                byte_len: 1024,
                original: (96, 96),
                crop: true,
            }) {
                rejected_count.push(rej);
            }
        }
        assert_eq!(by_count.pending_len(), MAX_PENDING_AVATAR_JOBS);
        assert_eq!(rejected_count, vec![17, 18, 19, 20]);

        // N1: Stale/superseded cancellation via `prune` and `pop_ready_matching`.
        by_count.prune(|id| id % 2 == 0);
        assert_eq!(by_count.pending_len(), 8);
        assert_eq!(by_count.pending_bytes(), 8 * 1024);
        // Skip ids < 10 while popping -> skips 2, 4, 6, 8 and pops 10 directly.
        let (_, popped) = by_count
            .pop_ready_matching(|id| id >= 10)
            .expect("job 10 matches");
        assert_eq!(popped.id, 10);
        assert_eq!(by_count.pending_len(), 3); // 12, 14, 16 remain
        assert_eq!(by_count.pending_bytes(), 3 * 1024);
    }

    /// Discriminates `images M1` (unit test): a decode error on a corrupt/unsupported file
    /// leaves `resize_supported == true`, whereas a silently ignored resize flips it to `false`.
    #[test]
    fn options_decode_error_never_flips_fallback_mode() {
        let mut resize_supported = true;
        // Bad-IDAT PNG / unsupported HEIC error -> returns Err, keeps resize_supported == true.
        let err = handle_options_decode_outcome::<&str, &str>(
            Err("could not be loaded"),
            (4200, 3000),
            (480, 360),
            &mut resize_supported,
        );
        assert_eq!(err, Err("could not be loaded"));
        assert!(
            resize_supported,
            "M1: single decode error must NOT flip resize_supported to false"
        );

        // Normal honoured resize -> returns Ok, keeps resize_supported == true.
        let ok = handle_options_decode_outcome::<&str, &str>(
            Ok(((480, 360), "bmp")),
            (4200, 3000),
            (480, 360),
            &mut resize_supported,
        );
        assert_eq!(ok, Ok("bmp"));
        assert!(resize_supported);

        // Silently ignored resize (full 4200×3000 returned) -> returns Ok and flips to false (L2).
        let ignored = handle_options_decode_outcome::<&str, &str>(
            Ok(((4200, 3000), "unresized")),
            (4200, 3000),
            (480, 360),
            &mut resize_supported,
        );
        assert_eq!(ignored, Ok("unresized"));
        assert!(!resize_supported);
    }

    /// Discriminates `images L1` timeout recovery and late-bitmap close:
    /// a hung fallback decode hitting its deadline releases `FallbackGate` immediately so
    /// the next queued decode succeeds, and any late-resolving bitmap is closed immediately.
    #[test]
    fn fallback_gate_timeout_releases_next_decode_and_closes_late_bitmap() {
        let gate = Rc::new(FallbackGate::default());
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        // Fake deadline controllable by a Cell.
        let deadline_fired = Rc::new(Cell::new(false));
        let fired_ref = Rc::clone(&deadline_fired);
        let deadline = std::future::poll_fn(move |_cx| {
            if fired_ref.get() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        });

        // Late-resolving bitmap tracker.
        struct FakeBitmap(Rc<Cell<bool>>);
        fn close_fake(b: FakeBitmap) {
            b.0.set(true);
        }
        let closed_flag = Rc::new(Cell::new(false));
        let (tx, rx) = bitmap_handoff(close_fake);

        let mut first = std::pin::pin!(run_guarded_fallback_with(
            &gate,
            || deadline,
            move || async move { rx.await.map_err(|()| "failed") },
            || "took too long to load",
        ));
        let second_deadline_started = Rc::new(Cell::new(false));
        let sd_ref = Rc::clone(&second_deadline_started);
        let mut second = std::pin::pin!(run_guarded_fallback_with(
            &gate,
            move || {
                sd_ref.set(true);
                std::future::pending::<()>()
            },
            || async { Ok::<_, &str>("second-ok") },
            || "took too long to load",
        ));

        // 1. First acquires gate and hangs; second stays queued behind it WITHOUT starting
        //    its deadline yet (`R3-5`).
        assert!(first.as_mut().poll(&mut cx).is_pending());
        assert!(gate.busy.get());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        assert!(
            !second_deadline_started.get(),
            "R3-5: fallback deadline must not start before FallbackAcquire succeeds"
        );

        // 2. Deadline fires -> first returns Err("took too long to load") and releases gate!
        deadline_fired.set(true);
        assert!(matches!(
            first.as_mut().poll(&mut cx),
            Poll::Ready(Err("took too long to load"))
        ));
        assert!(!gate.busy.get(), "L1: timed-out fallback must release gate");

        // 3. Second acquires gate immediately, starts its deadline, and succeeds.
        match second.as_mut().poll(&mut cx) {
            Poll::Ready(Ok((guard2, val))) => {
                assert_eq!(val, "second-ok");
                assert!(second_deadline_started.get());
                drop(guard2);
            }
            other => panic!(
                "expected second fallback decode to succeed, got {:?}",
                other.is_ready()
            ),
        }
        assert!(!gate.busy.get());

        // 4. R3-5: an already-expired deadline before work begins NEVER invokes `make_work`.
        let work_started = Rc::new(Cell::new(false));
        let ws_ref = Rc::clone(&work_started);
        let mut expired = std::pin::pin!(run_guarded_fallback_with(
            &gate,
            || std::future::ready(()),
            move || {
                ws_ref.set(true);
                async { Ok::<_, &str>("must-not-run") }
            },
            || "took too long to load",
        ));
        assert!(matches!(
            expired.as_mut().poll(&mut cx),
            Poll::Ready(Err("took too long to load"))
        ));
        assert!(
            !work_started.get(),
            "R3-5: expired deadline must never invoke make_work"
        );
        assert!(!gate.busy.get());

        // 5. Late-resolving bitmap from the timed-out call is closed immediately (L1 nit).
        assert!(!closed_flag.get());
        tx.deliver(Ok(FakeBitmap(Rc::clone(&closed_flag))));
        assert!(
            closed_flag.get(),
            "late-resolving bitmap after timeout must be closed immediately"
        );
    }

    #[test]
    fn fallback_gate_serializes_concurrent_acquires_and_is_cancel_safe() {
        let gate = Rc::new(FallbackGate::default());
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);

        let mut first = FallbackAcquire(Rc::clone(&gate));
        let mut second = FallbackAcquire(Rc::clone(&gate));
        let mut third = FallbackAcquire(Rc::clone(&gate));

        // First acquires immediately; second and third stay pending.
        let guard1 = match Pin::new(&mut first).poll(&mut cx) {
            Poll::Ready(g) => g,
            Poll::Pending => panic!("first acquire should succeed immediately"),
        };
        assert!(Pin::new(&mut second).poll(&mut cx).is_pending());
        assert!(Pin::new(&mut third).poll(&mut cx).is_pending());

        // Dropping a cancelled waiter (`second`) does not break the gate.
        drop(second);
        assert!(Pin::new(&mut third).poll(&mut cx).is_pending());

        // Dropping `guard1` releases the gate so `third` acquires immediately.
        drop(guard1);
        let guard3 = match Pin::new(&mut third).poll(&mut cx) {
            Poll::Ready(g) => g,
            Poll::Pending => panic!("third acquire should succeed after guard1 drops"),
        };
        drop(guard3);
        assert!(!gate.busy.get());
    }

    #[test]
    fn probe_png_is_valid_4x4_and_silent_resize_ignore_is_detected() {
        let hdr = matrix_rat_engine::engine::check_browser_bitmap_header(PROBE_PNG_4X4)
            .expect("embedded 4x4 probe PNG must pass header validation");
        assert_eq!(hdr.dimensions, (4, 4));
        assert_eq!(hdr.mime, "image/png");

        // Normal honoured resize -> false.
        assert!(!options_resize_was_ignored(
            (480, 360),
            (4032, 3024),
            (480, 360)
        ));
        // EXIF 90° rotated resize (480x640 or 360x480) -> false (not falsely treated as ignored).
        assert!(!options_resize_was_ignored(
            (480, 640),
            (4032, 3024),
            (480, 360)
        ));
        assert!(!options_resize_was_ignored(
            (360, 480),
            (4032, 3024),
            (480, 360)
        ));
        // Small image already under target -> false.
        assert!(!options_resize_was_ignored((96, 96), (96, 96), (192, 192)));

        // Silently ignored full-size output (normal, EXIF-swapped, or narrow banner) -> true.
        assert!(options_resize_was_ignored(
            (4032, 3024),
            (4032, 3024),
            (480, 360)
        ));
        assert!(options_resize_was_ignored(
            (3024, 4032),
            (4032, 3024),
            (480, 360)
        ));
        assert!(options_resize_was_ignored(
            (2000, 50),
            (2000, 50),
            (480, 360)
        ));
    }

    #[test]
    fn enqueue_avatar_job_prunes_and_rejects_overflow_before_allocating_payload() {
        use matrix_rat_engine::engine::AvatarScaleError;

        let mut queue: AvatarDownscaleQueue<u32> = AvatarDownscaleQueue::with_limits(2, 200);
        let mut built = 0usize;

        assert_eq!(
            enqueue_avatar_job(
                &mut queue,
                1,
                120,
                (600, 600),
                true,
                |_| true,
                || {
                    built += 1;
                    Some(1)
                }
            ),
            Ok(())
        );
        assert_eq!(built, 1);

        // Overflowing the byte cap rejects with RetryLater WITHOUT calling `make_payload`.
        assert_eq!(
            enqueue_avatar_job(
                &mut queue,
                2,
                120,
                (600, 600),
                true,
                |_| true,
                || {
                    built += 1;
                    Some(2)
                }
            ),
            Err(AvatarScaleError::RetryLater)
        );
        assert_eq!(
            built, 1,
            "overflowing avatar job must not allocate payload/Blob"
        );

        // Pruning a stale job before the capacity check admits the new job cleanly.
        assert_eq!(
            enqueue_avatar_job(
                &mut queue,
                3,
                120,
                (600, 600),
                false,
                |id| id != 1,
                || {
                    built += 1;
                    Some(3)
                }
            ),
            Ok(())
        );
        assert_eq!(built, 2);
        assert_eq!(queue.pending_len(), 1);
        assert_eq!(queue.pending_bytes(), 120);

        // Payload creation failure also maps to RetryLater without leaking queue capacity.
        assert_eq!(
            enqueue_avatar_job(&mut queue, 4, 40, (600, 600), true, |_| true, || None),
            Err(AvatarScaleError::RetryLater)
        );
        assert_eq!(queue.pending_len(), 1);
        assert_eq!(queue.pending_bytes(), 120);
    }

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

    #[test]
    fn avatar_downscale_timeout_and_typed_decode_errors_map_cleanly() {
        use matrix_rat_engine::engine::AvatarScaleError;

        assert_eq!(
            DecodeBlobError::TimedOut.into_avatar_scale_error(),
            AvatarScaleError::TimedOut
        );
        assert_eq!(
            DecodeBlobError::TransientCanvas.into_avatar_scale_error(),
            AvatarScaleError::RetryLater
        );
        assert_eq!(
            DecodeBlobError::TooLarge.into_avatar_scale_error(),
            AvatarScaleError::Failed
        );
        assert_eq!(
            DecodeBlobError::Damaged.into_avatar_scale_error(),
            AvatarScaleError::Failed
        );
        assert_eq!(
            DecodeBlobError::Failed.into_avatar_scale_error(),
            AvatarScaleError::Failed
        );

        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let fired = Rc::new(Cell::new(false));
        let fired_ref = Rc::clone(&fired);
        let mut job = std::pin::pin!(run_avatar_downscale_with_deadline(
            std::future::pending(),
            std::future::poll_fn(move |_cx| {
                if fired_ref.get() {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            }),
        ));
        assert!(job.as_mut().poll(&mut cx).is_pending());
        fired.set(true);
        assert_eq!(
            job.as_mut().poll(&mut cx),
            Poll::Ready(Err(AvatarScaleError::TimedOut))
        );
    }
}
