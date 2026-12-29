//! What a download may take: how many bytes may be on their way at a time ([`ByteBudget`], in the
//! browser alone), how many of them one gets after what its sender says of it, and how long it may
//! take, not counting the wait for the others ([`with_room`], [`whole_file`]).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;

use super::http::Refused;
use crate::rt;

/// Shared browser download budget (128 MiB, tracked in 1 MiB permits) across
/// concurrent picture fetches, browser file saves, audio, video downloads, and
/// cross-boundary media forwards: held in the app's memory or, saves and videos, by the
/// page.
#[cfg(any(target_family = "wasm", test))]
pub(super) const BROWSER_INFLIGHT_BUDGET_MIB: u32 = 128;

/// Shared inflight download byte budget tracked in 1 MiB permits.
///
/// Requests larger than `total_mib` clamp to `total_mib` (exclusive access) so a single
/// desktop 250 MB video never deadlocks while still preventing concurrent saves/audio/
/// pictures from stacking on top of it.
#[derive(Clone)]
pub(in crate::matrix) struct ByteBudget {
    permits: Arc<Semaphore>,
    total_mib: u32,
}

impl ByteBudget {
    pub(super) const MIB: u64 = 1024 * 1024;

    #[cfg(any(target_family = "wasm", test))]
    pub(in crate::matrix) fn new(total_mib: u32) -> Self {
        let total = total_mib.max(1);
        Self {
            permits: Arc::new(Semaphore::new(total as usize)),
            total_mib: total,
        }
    }

    pub(in crate::matrix) fn permits_for(&self, bytes: u64) -> u32 {
        let mib = bytes.div_ceil(Self::MIB).max(1);
        u32::try_from(mib)
            .unwrap_or(self.total_mib)
            .min(self.total_mib)
    }

    pub(in crate::matrix) async fn acquire(
        &self,
        bytes: u64,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, tokio::sync::AcquireError> {
        let count = self.permits_for(bytes);
        Arc::clone(&self.permits).acquire_many_owned(count).await
    }

    #[cfg(test)]
    pub(super) fn available_permits(&self) -> usize {
        self.permits.available_permits()
    }
}

/// Computes `(reserve_bytes, effective_limit)` for a transfer with optional sender-declared
/// size and hard upper ceiling `cap`.
///
/// When a declared size is present, adds a small slack (`max(1 MiB, declared / 8)`, clamped
/// to `cap`) and uses that same value for both reservation and transfer limit so exact-MiB
/// files and slightly off bridge metadata still download while genuinely under-declared
/// files fail cleanly with [`Refused::LargerThanDeclared`] without exceeding their
/// reservation. When no size is declared, falls back to `cap`.
pub(super) fn budget_reservation(declared: Option<u64>, cap: u64) -> (u64, u64) {
    match declared {
        Some(size) => {
            let clamped = size.min(cap);
            let slack = (clamped / 8).max(ByteBudget::MIB);
            let effective = clamped.saturating_add(slack).min(cap);
            (effective, effective)
        }
        None => (cap, cap),
    }
}

/// Extra budget reservation for downloads that may be cloned into the browser's SDK media
/// store (`cache == true`, which only writes entries up to `media_store::SMALL` =
/// `crate::upload::MAX_VIDEO_THUMBNAIL_BYTES` = 1 MiB).
///
/// Note: IndexedDB's structured-clone / encoding transient (~a few MiB during `put`) lives
/// outside the 128 MiB in-wasm byte budget; keeping cached entries <= 1 MiB keeps that
/// transient small.
pub(super) fn cache_copy_allowance(cache: bool, limit: u64) -> u64 {
    if cache {
        limit.min(crate::upload::MAX_VIDEO_THUMBNAIL_BYTES as u64)
    } else {
        0
    }
}

/// Bounded wait when acquiring shared browser download memory (`R3-1`).
///
/// Waiting on another large transfer stays *outside* the per-transfer `TIMEOUT` (`M-1`),
/// while this outer wait bound guarantees a queued picture gives up its picture slot
/// (and audio/video/save/forward report busy) instead of waiting up to 30 min behind a
/// slow desktop save.
const BUDGET_WAIT: Duration = Duration::from_secs(120);

/// Distinct retryable error returned when waiting for the shared download byte budget
/// hits [`BUDGET_WAIT`] (`R3-1`).
pub(crate) const BUSY_DOWNLOAD: &str = "waiting for another download";

/// Distinguishes an under-declared transfer (`effective_limit < hard_cap` and actual size
/// within `hard_cap`) from a transfer that exceeded the hard platform/app cap (`downloads N3`).
fn classify_refused(
    refused: Refused,
    declared: Option<u64>,
    effective_limit: u64,
    hard_cap: u64,
) -> Refused {
    match refused {
        Refused::TooLarge(actual)
            if effective_limit < hard_cap && actual.is_none_or(|size| size <= hard_cap) =>
        {
            match declared {
                Some(declared) => Refused::LargerThanDeclared { actual, declared },
                None => Refused::TooLarge(actual),
            }
        }
        Refused::TooLarge(actual) => Refused::TooLarge(actual),
        Refused::LargerThanDeclared { actual, declared } => {
            Refused::LargerThanDeclared { actual, declared }
        }
        Refused::Busy => Refused::Busy,
        Refused::Failed => Refused::Failed,
    }
}

async fn acquire_budget(
    budget: Option<&ByteBudget>,
    bytes: u64,
) -> Result<Option<tokio::sync::OwnedSemaphorePermit>, Refused> {
    let Some(budget) = budget else {
        return Ok(None);
    };
    match rt::timeout(BUDGET_WAIT, budget.acquire(bytes)).await {
        Ok(Ok(permit)) => Ok(Some(permit)),
        Ok(Err(_)) => Err(Refused::Failed),
        Err(_) => Err(Refused::Busy),
    }
}

/// Why something was not had for which there had to be room first.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NotHad {
    Refused(Refused),
    /// Once there was room, it took longer than it may.
    TookTooLong,
}

impl NotHad {
    /// See [`classify_refused`].
    pub(super) fn classified(self, declared: Option<u64>, limit: u64, cap: u64) -> Self {
        match self {
            Self::Refused(refused) => {
                Self::Refused(classify_refused(refused, declared, limit, cap))
            }
            Self::TookTooLong => Self::TookTooLong,
        }
    }
}

/// Does `download` once there are `reserve` bytes for it in `budget`, and gives them back when it
/// is over. Waiting for them does not count as time it takes: others are waited for, up to
/// [`BUDGET_WAIT`].
pub(super) async fn with_room<T>(
    budget: Option<&ByteBudget>,
    reserve: u64,
    time: &mut TimeoutBudget,
    download: impl Future<Output = Result<T, Refused>>,
) -> Result<T, NotHad> {
    let _room = acquire_budget(budget, reserve)
        .await
        .map_err(NotHad::Refused)?;
    match time.run(download).await {
        Ok(got) => got.map_err(NotHad::Refused),
        Err(()) => Err(NotHad::TookTooLong),
    }
}

/// Has `download` get a whole file of at most `cap` bytes, of which its sender says that it has
/// `declared`. Without a request if that is more than `cap`; else `download` is told how many
/// bytes the file may have after what was declared ([`budget_reservation`]), and there is room
/// for them before it begins, and for the copy if the SDK's store gets one (`kept`).
pub(super) async fn whole_file<T, F>(
    budget: Option<&ByteBudget>,
    declared: Option<u64>,
    cap: u64,
    kept: bool,
    within: Duration,
    download: impl FnOnce(u64) -> F,
) -> Result<T, NotHad>
where
    F: Future<Output = Result<T, Refused>>,
{
    if let Some(size) = declared.filter(|size| *size > cap) {
        return Err(NotHad::Refused(Refused::TooLarge(Some(size))));
    }
    let (reserve, limit) = budget_reservation(declared, cap);
    let reserve = reserve.saturating_add(cache_copy_allowance(kept, limit));
    let mut time = TimeoutBudget::new(within);
    let got = with_room(budget, reserve, &mut time, download(limit)).await;
    got.map_err(|not| not.classified(declared, limit, cap))
}

/// Single remaining-time budget shared across all picture fallback steps and native
/// decode (`downloads N1`), excluding time spent waiting on [`ByteBudget`] (`M-1`).
///
/// Uses Tokio's clock on native (so `tokio::time::pause()` drives it deterministically)
/// and `crate::time::Instant` (`performance.now()`) on wasm32.
pub(super) struct TimeoutBudget {
    remaining: Duration,
}

impl TimeoutBudget {
    pub(super) fn new(total: Duration) -> Self {
        Self { remaining: total }
    }

    #[cfg(not(target_family = "wasm"))]
    pub(super) fn wall_deadline(&self) -> Option<std::time::Instant> {
        std::time::Instant::now().checked_add(self.remaining)
    }

    pub(super) async fn run<F, T>(&mut self, future: F) -> Result<T, ()>
    where
        F: std::future::Future<Output = T>,
    {
        if self.remaining.is_zero() {
            return Err(());
        }
        #[cfg(not(target_family = "wasm"))]
        let start = tokio::time::Instant::now();
        #[cfg(target_family = "wasm")]
        let start = crate::time::Instant::now();
        let result = rt::timeout(self.remaining, future).await;
        self.remaining = self.remaining.saturating_sub(start.elapsed());
        result.map_err(|_| ())
    }
}

#[cfg(test)]
mod tests;
