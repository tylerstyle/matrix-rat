//! How often something is done about broken sessions, whatever others send. A [`Limiter`] holds
//! back what is done again too soon for one device ([`PeerDevice`]) or one user, and what is done
//! too often for all of them together. There is one for the repairs that are sent, one for the
//! questions to the server, and one for the looks through the user's rooms.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::Duration;

use matrix_sdk::ruma::{OwnedDeviceId, OwnedUserId};

use crate::time::Instant;

/// Maximum distinct peer devices remembered in the cooldown table.
pub(super) const MAX_COOLDOWN_ENTRIES: usize = 256;
/// Cooldown per `(user_id, device_id)`: matches `SessionManager::UNWEDGING_INTERVAL` (1 h)
/// and prevents ping-pong loops when both peers are within the SDK's 1 h window.
pub(super) const PER_DEVICE_COOLDOWN: Duration = Duration::from_secs(60 * 60);
/// Minimum spacing between any two repair sends.
const GLOBAL_SPACING: Duration = Duration::from_secs(2);
/// Sliding window for the global repair cap.
pub(super) const GLOBAL_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Maximum repair sends across all peers within [`GLOBAL_WINDOW`].
pub(super) const GLOBAL_WINDOW_MAX: usize = 10;
/// Per-sender cooldown on the local joined-room scan so hostile to-device spam cannot
/// amplify local store reads.
pub(super) const ROOM_SCAN_COOLDOWN: Duration = Duration::from_secs(15);

/// Resolved peer device key for the cooldown map.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct PeerDevice {
    pub(super) user: OwnedUserId,
    pub(super) device: OwnedDeviceId,
}

impl fmt::Debug for PeerDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PeerDevice(..)")
    }
}

/// Decision returned by [`Limiter::check_and_reserve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    /// Proceed with the repair send now (cooldown and global budget already reserved).
    SendNow,
    /// Wait this long for global spacing, then call [`Limiter::check_and_reserve`] again.
    Wait(Duration),
    /// Drop this repair attempt (peer on cooldown or global sliding window full).
    Drop,
}

/// Bounded per-device cooldown and global rate limiter for unwedge `m.dummy` sends.
pub(super) struct Limiter {
    per_device_cooldown: Duration,
    global_spacing: Duration,
    global_window: Duration,
    global_window_max: usize,
    max_entries: usize,
    cooldowns: HashMap<PeerDevice, Instant>,
    recent: VecDeque<Instant>,
    last_send: Option<Instant>,
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new(
            PER_DEVICE_COOLDOWN,
            GLOBAL_SPACING,
            GLOBAL_WINDOW,
            GLOBAL_WINDOW_MAX,
            MAX_COOLDOWN_ENTRIES,
        )
    }
}

impl Limiter {
    pub(super) fn new(
        per_device_cooldown: Duration,
        global_spacing: Duration,
        global_window: Duration,
        global_window_max: usize,
        max_entries: usize,
    ) -> Self {
        Self {
            per_device_cooldown,
            global_spacing,
            global_window,
            global_window_max,
            max_entries: max_entries.max(1),
            cooldowns: HashMap::new(),
            recent: VecDeque::new(),
            last_send: None,
        }
    }

    /// Read-only check matching [`Self::check_and_reserve`] without consuming budget.
    pub(super) fn would_allow(&self, peer: &PeerDevice, now: Instant) -> bool {
        if let Some(&last) = self.cooldowns.get(peer)
            && now.saturating_duration_since(last) < self.per_device_cooldown
        {
            return false;
        }
        let active_recent = self
            .recent
            .iter()
            .filter(|&&at| now.saturating_duration_since(at) < self.global_window)
            .count();
        if active_recent >= self.global_window_max {
            return false;
        }
        if let Some(last) = self.last_send
            && now.saturating_duration_since(last) < self.global_spacing
        {
            return false;
        }
        true
    }

    pub(super) fn check_and_reserve(&mut self, peer: PeerDevice, now: Instant) -> Decision {
        while let Some(&oldest) = self.recent.front() {
            if now.saturating_duration_since(oldest) >= self.global_window {
                self.recent.pop_front();
            } else {
                break;
            }
        }

        if let Some(&last) = self.cooldowns.get(&peer)
            && now.saturating_duration_since(last) < self.per_device_cooldown
        {
            return Decision::Drop;
        }

        if self.recent.len() >= self.global_window_max {
            return Decision::Drop;
        }

        if let Some(last) = self.last_send {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < self.global_spacing {
                return Decision::Wait(self.global_spacing.saturating_sub(elapsed));
            }
        }

        if !self.cooldowns.contains_key(&peer)
            && self.cooldowns.len() >= self.max_entries
            && let Some(oldest_key) = self
                .cooldowns
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(k, _)| k.clone())
        {
            self.cooldowns.remove(&oldest_key);
        }

        self.cooldowns.insert(peer, now);
        self.recent.push_back(now);
        self.last_send = Some(now);
        Decision::SendNow
    }
}

#[cfg(test)]
mod tests;
