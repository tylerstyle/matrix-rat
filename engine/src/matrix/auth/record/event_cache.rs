//! Deleting the message cache alone, at a start: the user asked for it, or the app crashed twice
//! within a minute. The login and the keys stay.

use super::databases::is_store_prefix;
use crate::matrix::auth::kv::Kv;

/// Exact IndexedDB suffix created by `matrix-sdk-indexeddb`'s
/// `IndexeddbEventCacheStoreBuilder::with_prefix(store)` (`DEFAULT_DATABASE_NAME = "event_cache"`).
pub(crate) const EVENT_CACHE_SUFFIX: &str = "::event_cache";

/// Returns ONLY the event-cache IndexedDB database name (`{store}::event_cache`) for a
/// valid `mr-<24hex>` store prefix — NEVER crypto, state, media, or session keys (`A1-7`).
pub(crate) fn event_cache_database(store: &str) -> Option<String> {
    is_store_prefix(store).then(|| format!("{store}{EVENT_CACHE_SUFFIX}"))
}

/// Exact delete set for a message-cache reset: at most one database (`{store}::event_cache`).
pub(crate) fn event_cache_reset_databases(store: &str) -> Vec<String> {
    event_cache_database(store).into_iter().collect()
}

/// Outcome of a time-bounded IndexedDB database delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeleteOutcome {
    Deleted,
    Blocked,
    Unsupported,
    ProbeTimedOut,
    Failed,
    TimedOut,
}

/// Maps a startup event-cache reset reason and its real delete outcome to `(console_kind,
/// user_notice)`: never reports `"reset"` when the delete was skipped, blocked, timed out,
/// or failed.
pub(crate) fn event_cache_reset_outcome(
    reason: EventCacheReset,
    outcome: DeleteOutcome,
) -> (&'static str, &'static str) {
    match outcome {
        DeleteOutcome::Deleted => match reason {
            EventCacheReset::CrashLoop => (
                "message cache reset after repeated crash",
                "Message cache was reset after repeated crashes; login and encryption keys were kept.",
            ),
            EventCacheReset::Requested => (
                "message cache reset as requested",
                "Message cache was reset; login and encryption keys were kept.",
            ),
        },
        DeleteOutcome::Blocked => (
            "message cache reset skipped: another tab holds the cache open",
            "Couldn't reset the message cache while another tab uses it.",
        ),
        DeleteOutcome::Unsupported => (
            "message cache reset skipped: Web Locks unavailable",
            "Message cache reset cannot be done in this browser; close other matrix-rat tabs or clear site data instead.",
        ),
        DeleteOutcome::ProbeTimedOut => (
            "message cache reset skipped: could not check other tabs",
            "Could not check whether another tab uses the message cache; close other matrix-rat tabs and try again.",
        ),
        DeleteOutcome::TimedOut => (
            "message cache reset timed out",
            "Couldn't reset the message cache in time.",
        ),
        DeleteOutcome::Failed => (
            "message cache reset failed",
            "Couldn't reset the message cache.",
        ),
    }
}

/// Why startup is resetting `{store}::event_cache` before opening IndexedDB (`A1-7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EventCacheReset {
    /// User clicked "Reload & reset message cache" (`mr.reset_event_cache = "1"`).
    Requested,
    /// Two or more crashes occurred within 60 seconds (`mr.crash_loop`).
    CrashLoop,
}

/// Inspects `sessionStorage` (`mr.reset_event_cache` and `mr.crash_loop`) once on startup.
/// Consumes and clears both keys when a reset triggers so the reset never loops; keeps a
/// single recent crash timestamp intact so a second crash within 60 s triggers on reload,
/// and sweeps stale or corrupt values cleanly (`A1-7`).
pub(crate) fn take_event_cache_reset(
    session: &dyn Kv,
    now_secs: Option<u64>,
) -> Option<EventCacheReset> {
    let requested = session.get(crate::crash::RESET_EVENT_CACHE_KEY);
    if requested.as_deref() == Some("1") {
        session.remove(crate::crash::RESET_EVENT_CACHE_KEY);
        session.remove(crate::crash::CRASH_LOOP_KEY);
        return Some(EventCacheReset::Requested);
    }
    if requested.is_some() {
        session.remove(crate::crash::RESET_EVENT_CACHE_KEY);
    }
    let loop_raw = session.get(crate::crash::CRASH_LOOP_KEY);
    let now = now_secs?;
    if crate::crash::is_rapid_crash_loop(loop_raw.as_deref(), now) {
        session.remove(crate::crash::CRASH_LOOP_KEY);
        return Some(EventCacheReset::CrashLoop);
    }
    if loop_raw.is_some() && !crate::crash::is_recent_crash_loop_entry(loop_raw.as_deref(), now) {
        session.remove(crate::crash::CRASH_LOOP_KEY);
    }
    None
}

#[cfg(test)]
mod tests;
