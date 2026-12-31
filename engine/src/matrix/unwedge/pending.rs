//! Events whose sender's device is not known here yet: they wait in [`PendingDevices`], a few of
//! them and not for long, until the SDK has heard of the device.

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use super::{Candidate, QUEUE_CAP};
use crate::time::Instant;

/// Maximum unresolved candidates held while waiting for the SDK's device sync to populate
/// the local crypto store.
const MAX_PENDING_DEVICES: usize = QUEUE_CAP;
/// How long an unresolved candidate waits for device keys before expiring.
const PENDING_DEVICE_TTL: Duration = Duration::from_secs(15);

struct PendingEntry {
    candidate: Candidate,
    added_at: Instant,
}

/// Bounded, TTL-expiring set of unwedge candidates whose sender device keys are not yet
/// in the local crypto store (e.g. a wedged to-device event arrived in the first sync
/// response before startup `/keys/query` or room-member sync committed).
pub(super) struct PendingDevices {
    max_entries: usize,
    ttl: Duration,
    entries: VecDeque<PendingEntry>,
}

impl fmt::Debug for PendingDevices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingDevices")
            .field("len", &self.entries.len())
            .finish()
    }
}

impl Default for PendingDevices {
    fn default() -> Self {
        Self::new(MAX_PENDING_DEVICES, PENDING_DEVICE_TTL)
    }
}

impl PendingDevices {
    fn new(max_entries: usize, ttl: Duration) -> Self {
        Self {
            max_entries: max_entries.max(1),
            ttl,
            entries: VecDeque::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn prune(&mut self, now: Instant) {
        self.entries
            .retain(|entry| now.saturating_duration_since(entry.added_at) < self.ttl);
    }

    /// Inserts `candidate` if not already waiting, evicting the oldest entry at capacity.
    /// Does not refresh an existing entry's expiry so spam cannot pin entries alive.
    pub(super) fn push(&mut self, candidate: Candidate, now: Instant) {
        self.prune(now);
        if self
            .entries
            .iter()
            .any(|entry| entry.candidate == candidate)
        {
            return;
        }
        if self.entries.len() >= self.max_entries {
            self.entries.pop_front();
        }
        self.entries.push_back(PendingEntry {
            candidate,
            added_at: now,
        });
    }

    /// Prunes expired entries and extracts every waiting candidate matching `pred`.
    pub(super) fn take_matching<F>(&mut self, now: Instant, mut pred: F) -> Vec<Candidate>
    where
        F: FnMut(&Candidate) -> bool,
    {
        self.prune(now);
        let mut matched = Vec::new();
        let mut remaining = VecDeque::with_capacity(self.entries.len());
        while let Some(entry) = self.entries.pop_front() {
            if pred(&entry.candidate) {
                matched.push(entry.candidate);
            } else {
                remaining.push_back(entry);
            }
        }
        self.entries = remaining;
        matched
    }

    /// Prunes expired entries and returns waiting candidates for local re-check.
    pub(super) fn candidates(&mut self, now: Instant) -> Vec<Candidate> {
        self.prune(now);
        self.entries
            .iter()
            .map(|entry| entry.candidate.clone())
            .collect()
    }

    /// Removes a resolved candidate from the waiting set.
    pub(super) fn remove(&mut self, candidate: &Candidate) {
        self.entries.retain(|entry| &entry.candidate != candidate);
    }
}

#[cfg(test)]
mod tests;
