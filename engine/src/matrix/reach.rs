//! Whether the sync reaches the server, for those who fail and are not told why.
//!
//! Most errors of the SDK hold the request that failed, and `reason` says from it what became of
//! that. The ones of the push rules name a step and nothing else: a server that refused and a
//! server that nobody reached look the same there. The sync asks the same server all the time, and
//! its errors are whole. So it notes here whether anybody was there the last time that it could tell
//! (`sync_retry::Retry::heard`), and who knows nothing else looks it up.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Every copy tells the same.
#[derive(Debug, Clone, Default)]
pub(super) struct Reach {
    lost: Arc<AtomicBool>,
}

impl Reach {
    /// Whether the sync found nobody, and nothing was heard of the server since. (That it then got no
    /// answer in time, or failed on this device, does not bring the server back.) Where this is false
    /// it is not known: the sync may not have noticed yet.
    pub(super) fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    pub(super) fn set_lost(&self, lost: bool) {
        self.lost.store(lost, Ordering::Relaxed);
    }
}
