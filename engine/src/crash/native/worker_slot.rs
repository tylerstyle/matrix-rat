//! Where a thread in the background failed. The hook only keeps it here: whoever watches the worker
//! writes the note, and only if nobody caught the panic.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering, fence};

use crate::crash::MAX_WHERE_LEN;

/// Lock-free, heap-free single-slot stash for the most recent uncaught background-thread
/// panic location (`place:line` + UTC unix seconds). Zero `Mutex`es so it can never
/// poison or deadlock inside the panic hook, and never writes `last-crash.txt` directly —
/// a worker supervisor calls [`record_worker_panic`](super::record_worker_panic) only on uncaught
/// `JoinError::is_panic()`, preventing false notes from `catch_unwind` (`#5416`).
pub(super) struct WorkerPanicSlot {
    /// `0` = empty; even `> 0` = published snapshot; odd = writer in progress.
    seq: AtomicU64,
    len: AtomicUsize,
    when_secs: AtomicU64,
    has_when: AtomicBool,
    supervised: AtomicBool,
    location: [AtomicU8; MAX_WHERE_LEN],
}

impl WorkerPanicSlot {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            len: AtomicUsize::new(0),
            when_secs: AtomicU64::new(0),
            has_when: AtomicBool::new(false),
            supervised: AtomicBool::new(false),
            location: [const { AtomicU8::new(0) }; MAX_WHERE_LEN],
        }
    }

    pub(super) fn store(&self, location: &[u8], when_secs: Option<u64>, supervised: bool) {
        let cur = self.seq.load(Ordering::Acquire);
        if cur & 1 != 0 {
            // Another thread is mid-write; never spin inside a panic hook.
            return;
        }
        // Never let an unsupervised background panic clobber an undrained supervised
        // worker panic (or any already-occupied slot from an earlier uncaught panic).
        if cur != 0 && (!supervised || self.supervised.load(Ordering::Acquire)) {
            return;
        }
        let writing = cur.wrapping_add(1);
        if self
            .seq
            .compare_exchange(cur, writing, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let n = location.len().min(MAX_WHERE_LEN);
        for (dst, &byte) in self.location.iter().zip(location.iter()).take(n) {
            dst.store(byte, Ordering::Relaxed);
        }
        self.len.store(n, Ordering::Relaxed);
        self.supervised.store(supervised, Ordering::Relaxed);
        match when_secs {
            Some(secs) => {
                self.when_secs.store(secs, Ordering::Relaxed);
                self.has_when.store(true, Ordering::Relaxed);
            }
            None => {
                self.when_secs.store(0, Ordering::Relaxed);
                self.has_when.store(false, Ordering::Relaxed);
            }
        }
        // Guarantee even non-zero sequence number so `0` remains reserved for "empty".
        let published = writing.wrapping_add(1);
        let published = if published == 0 { 2 } else { published };
        self.seq.store(published, Ordering::Release);
    }

    pub(super) fn take_into(&self, dst: &mut [u8; MAX_WHERE_LEN]) -> Option<(usize, Option<u64>)> {
        for _ in 0..4 {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 == 0 || (s1 & 1) != 0 {
                return None;
            }
            let n = self.len.load(Ordering::Relaxed).min(MAX_WHERE_LEN);
            for (out, src) in dst.iter_mut().zip(self.location.iter()).take(n) {
                *out = src.load(Ordering::Relaxed);
            }
            let when = self
                .has_when
                .load(Ordering::Relaxed)
                .then(|| self.when_secs.load(Ordering::Relaxed));
            fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Relaxed);
            if s1 == s2
                && self
                    .seq
                    .compare_exchange(s1, 0, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                // Do not write `self.supervised = false` after resetting `seq` to 0:
                // a concurrent supervised `store` could already have claimed `seq == 0`
                // and set `supervised = true`, and every subsequent `store` overwrites
                // `supervised` before publishing (N4).
                return Some((n, when));
            }
        }
        None
    }

    #[cfg(test)]
    pub(super) fn clear(&self) {
        let mut scratch = [0u8; MAX_WHERE_LEN];
        let _ = self.take_into(&mut scratch);
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.seq.load(Ordering::Acquire) == 0
    }

    #[cfg(test)]
    pub(super) fn is_supervised(&self) -> bool {
        self.seq.load(Ordering::Acquire) != 0 && self.supervised.load(Ordering::Acquire)
    }
}

pub(super) static WORKER_PANIC_SLOT: WorkerPanicSlot = WorkerPanicSlot::new();
