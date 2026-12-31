//! The section "Caches" of the doctor's report, and the sizes it is made from ([`Caches`]): the
//! stores of the SDK, the media it keeps, and in the browser what the whole site takes.
//!
//! Measuring takes a moment, so each part is asked for when the window opens and put in when it
//! arrives ([`Measure`]). A size that a store does not tell is said to be unknown; it is never
//! shown as a zero.

use super::{Level, Line, Section, fine, with};
use crate::platform::Platform;
use crate::text::join_and;

/// The sizes of the SDK's stores in bytes, as far as the backend can tell them: SQLite
/// says all of them, IndexedDB only the media store's. `None`: not reported (never a
/// zero that looks real).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoreSizes {
    pub state: Option<u64>,
    pub crypto: Option<u64>,
    pub event_cache: Option<u64>,
    pub media: Option<u64>,
    pub search_index: Option<u64>,
}

/// How many cached media events of one kind, and the bytes of their cached copies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaKindUsage {
    pub count: u64,
    pub size: u64,
}

/// What the SDK's `media_metrics` found: totals and counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaCacheMetrics {
    pub total_count: u64,
    pub total_size: u64,
    pub images: MediaKindUsage,
    pub videos: MediaKindUsage,
    pub audio: MediaKindUsage,
    pub files: MediaKindUsage,
}

/// The browser's estimate for the whole origin (`navigator.storage.estimate()`), bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StorageEstimate {
    pub usage: Option<u64>,
    pub quota: Option<u64>,
}

/// A measurement that takes a moment: asked for, answered, or not to be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure<T> {
    Pending,
    Ready(T),
    Unavailable,
}

/// What the doctor's "Caches" section is made from; each part is `None` where it is not
/// asked for (no session, not the browser).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caches {
    pub stores: Option<Measure<StoreSizes>>,
    pub media: Option<Measure<MediaCacheMetrics>>,
    pub browser_origin: Option<Measure<StorageEstimate>>,
}

/// `1 item`, `12 items`.
fn count_word(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A line of the "Caches" section for a size the store may not report: never a zero that
/// looks real.
fn size_line(label: &'static str, size: Option<u64>, why: &str) -> Line {
    match size {
        Some(bytes) => fine(label, crate::images::human_size(bytes)),
        None => with(label, "not available", Level::Note, why),
    }
}

/// What the caches take: the stores the SDK keeps, the media it has cached for the events
/// it holds, and in the browser the whole site's share of the disk. Labels stay short
/// (13 columns is what a phone's popup gives them); nothing here is "missing".
pub(super) fn caches(platform: Platform, measured: &Caches) -> Section {
    use crate::images::human_size;
    let browser = platform.is_browser();
    let mut lines = Vec::new();
    if let Some(origin) = measured.browser_origin {
        lines.push(match origin {
            Measure::Pending => fine("Site storage", "measuring…"),
            Measure::Unavailable
            | Measure::Ready(StorageEstimate {
                usage: None,
                quota: None,
            }) => with(
                "Site storage",
                "not available",
                Level::Note,
                "the browser did not report an estimate",
            ),
            Measure::Ready(StorageEstimate {
                usage: Some(used),
                quota: Some(quota),
            }) => fine(
                "Site storage",
                format!("{} of {}", human_size(used), human_size(quota)),
            ),
            Measure::Ready(StorageEstimate {
                usage: Some(used),
                quota: None,
            }) => fine("Site storage", format!("{} used", human_size(used))),
            Measure::Ready(StorageEstimate {
                usage: None,
                quota: Some(quota),
            }) => fine("Site storage", format!("up to {}", human_size(quota))),
        });
    }
    if let Some(stores) = measured.stores {
        let (pending_label, label) = if browser {
            ("Media cache", "Media cache")
        } else {
            ("Stores", "Stores")
        };
        match stores {
            Measure::Pending => lines.push(fine(pending_label, "measuring…")),
            Measure::Unavailable => lines.push(with(
                label,
                "not available",
                Level::Note,
                "could not read store sizes",
            )),
            Measure::Ready(sizes) if !browser => {
                const NOT_REPORTED: &str = "not reported by the store";
                lines.push(size_line("State", sizes.state, NOT_REPORTED));
                lines.push(size_line("Crypto", sizes.crypto, NOT_REPORTED));
                lines.push(size_line("Event cache", sizes.event_cache, NOT_REPORTED));
                lines.push(size_line("Media cache", sizes.media, NOT_REPORTED));
                lines.push(size_line(
                    "Search index",
                    sizes.search_index,
                    "not created yet, or not reported by the store",
                ));
                let all = [
                    sizes.state,
                    sizes.crypto,
                    sizes.event_cache,
                    sizes.media,
                    sizes.search_index,
                ];
                if all.iter().all(Option::is_some) {
                    let total = all
                        .iter()
                        .flatten()
                        .fold(0u64, |sum, bytes| sum.saturating_add(*bytes));
                    lines.push(fine("Total", human_size(total)));
                }
            }
            Measure::Ready(sizes) => {
                lines.push(size_line(
                    "Media cache",
                    sizes.media,
                    "not reported by the store",
                ));
                let mut unmeasured = Vec::new();
                for (label, name, size) in [
                    ("State", "state", sizes.state),
                    ("Crypto", "crypto", sizes.crypto),
                    ("Event cache", "event cache", sizes.event_cache),
                ] {
                    match size {
                        Some(bytes) => lines.push(fine(label, human_size(bytes))),
                        None => unmeasured.push(name),
                    }
                }
                if !unmeasured.is_empty() {
                    lines.push(with(
                        "Other stores",
                        "cannot be measured here",
                        Level::Note,
                        &format!(
                            "the browser's storage does not tell the size of the {} store",
                            join_and(&unmeasured)
                        ),
                    ));
                }
                if let Some(bytes) = sizes.search_index {
                    lines.push(fine("Search index", human_size(bytes)));
                }
            }
        }
    }
    if let Some(media) = measured.media {
        lines.push(match media {
            Measure::Pending => fine("Cached media", "measuring…"),
            Measure::Unavailable => with(
                "Cached media",
                "not available",
                Level::Note,
                "could not measure cached media",
            ),
            Measure::Ready(found) => {
                let value = format!(
                    "{} ({})",
                    human_size(found.total_size),
                    count_word(found.total_count, "item", "items")
                );
                let parts: Vec<String> = [
                    (found.images, "image", "images"),
                    (found.videos, "video", "videos"),
                    (found.audio, "audio clip", "audio clips"),
                    (found.files, "file", "files"),
                ]
                .into_iter()
                .filter(|(usage, _, _)| usage.count > 0)
                .map(|(usage, one, many)| {
                    format!(
                        "{} ({})",
                        count_word(usage.count, one, many),
                        human_size(usage.size)
                    )
                })
                .collect();
                if parts.is_empty() {
                    fine("Cached media", value)
                } else {
                    with("Cached media", value, Level::Fine, &parts.join(", "))
                }
            }
        });
    }
    Section {
        title: "Caches",
        lines,
    }
}

#[cfg(test)]
mod tests;
