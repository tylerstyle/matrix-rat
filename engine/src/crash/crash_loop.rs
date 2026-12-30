//! Crashes that follow each other within a minute, in the browser: what the page keeps of the
//! messages may be what breaks it, so that is emptied at the next start.

use core::fmt::Write as _;

use super::{
    CRASH_LOOP_MAX_ENTRIES, CRASH_LOOP_MAX_RAW_BYTES, CRASH_LOOP_STALE_SECS, CRASH_LOOP_THRESHOLD,
    CRASH_LOOP_WINDOW_SECS,
};

fn parse_crash_loop_timestamps(raw: Option<&str>) -> Option<Vec<u64>> {
    let raw = raw?.trim();
    if raw.is_empty() || raw.len() > CRASH_LOOP_MAX_RAW_BYTES {
        return None;
    }
    let mut out = Vec::new();
    for part in raw.split(',') {
        if part.is_empty() || part.len() > 20 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let ts = part.parse::<u64>().ok()?;
        out.push(ts);
        if out.len() > CRASH_LOOP_MAX_ENTRIES * 2 {
            return None;
        }
    }
    Some(out)
}

/// Appends `now_secs` to an existing `mr.crash_loop` value, pruning timestamps older than
/// [`CRASH_LOOP_WINDOW_SECS`] (or in the future) and capping the list to
/// [`CRASH_LOOP_MAX_ENTRIES`]. Malformed prior values are discarded cleanly.
pub fn record_crash_loop(existing: Option<&str>, now_secs: u64) -> String {
    let mut recent: Vec<u64> = parse_crash_loop_timestamps(existing)
        .unwrap_or_default()
        .into_iter()
        .filter(|&ts| ts <= now_secs && now_secs.saturating_sub(ts) <= CRASH_LOOP_WINDOW_SECS)
        .collect();
    recent.push(now_secs);
    if recent.len() > CRASH_LOOP_MAX_ENTRIES {
        let drop_n = recent.len() - CRASH_LOOP_MAX_ENTRIES;
        recent.drain(..drop_n);
    }
    let mut out = String::new();
    for (idx, ts) in recent.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{ts}");
    }
    out
}

/// Returns `true` when `raw` (`mr.crash_loop`) records at least [`CRASH_LOOP_THRESHOLD`]
/// crashes within [`CRASH_LOOP_WINDOW_SECS`] (with the latest crash within
/// [`CRASH_LOOP_STALE_SECS`] of `now_secs`). Rejects corrupt, oversized, or stale values.
pub fn is_rapid_crash_loop(raw: Option<&str>, now_secs: u64) -> bool {
    let Some(all) = parse_crash_loop_timestamps(raw) else {
        return false;
    };
    let valid: Vec<u64> = all
        .into_iter()
        .filter(|&ts| ts <= now_secs.saturating_add(5))
        .collect();
    if valid.len() < CRASH_LOOP_THRESHOLD {
        return false;
    }
    let Some(&latest) = valid.iter().max() else {
        return false;
    };
    if now_secs.saturating_sub(latest) > CRASH_LOOP_STALE_SECS {
        return false;
    }
    let in_window = valid
        .iter()
        .filter(|&&ts| latest.saturating_sub(ts) <= CRASH_LOOP_WINDOW_SECS)
        .count();
    in_window >= CRASH_LOOP_THRESHOLD
}

/// Whether `raw` (`mr.crash_loop`) is valid and still has at least one recent crash
/// timestamp worth keeping for this tab session (within [`CRASH_LOOP_STALE_SECS`]).
pub fn is_recent_crash_loop_entry(raw: Option<&str>, now_secs: u64) -> bool {
    let Some(all) = parse_crash_loop_timestamps(raw) else {
        return false;
    };
    all.into_iter().any(|ts| {
        ts <= now_secs.saturating_add(5) && now_secs.saturating_sub(ts) <= CRASH_LOOP_STALE_SECS
    })
}
