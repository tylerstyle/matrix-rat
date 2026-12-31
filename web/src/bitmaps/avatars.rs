//! Avatars and custom emoji that the page has to make small, as the server gave them moving, or
//! large (in pixels, or as a file). They wait in a queue of their own and are done one at a time.
//! The queue takes only so many, and only so many bytes: of what does not fit the engine is told to
//! try it again later.

use std::collections::VecDeque;
use std::future::Future;
use std::task::Poll;

/// Maximum number of waiting jobs kept in [`AvatarDownscaleQueue`] (`images N1`).
#[cfg(any(target_family = "wasm", test))]
pub(crate) const MAX_PENDING_AVATAR_JOBS: usize = 16;

/// Maximum cumulative compressed byte size of waiting jobs kept in [`AvatarDownscaleQueue`]
/// (`images N1`). On wasm32 payloads are converted to JS `Blob`s on enqueue so waiting jobs
/// hold zero bytes in wasm linear memory while still keeping browser blob memory bounded.
#[cfg(any(target_family = "wasm", test))]
pub(crate) const MAX_PENDING_AVATAR_BYTES: usize = 4 * 1024 * 1024;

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

#[cfg(test)]
mod tests;
