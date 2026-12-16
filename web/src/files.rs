//! Pure rules for files in the browser (docs/WEB-PHASE-2.md §4): picker attributes,
//! pre-read size checks against what the app sends (`App::send_limit`: 100 MiB, or the
//! server's limit where that is smaller) and what it reads whole ([`read_whole`]),
//! fallback names for unnamed pasted files, drag-type detection and download defaults.
//! Tested natively in `cargo test --workspace`.

use std::collections::VecDeque;
use std::time::Duration;

/// The `accept` attribute when the app asks for pictures only (avatars).
pub const IMAGE_ACCEPT: &str = "image/*";

/// How long an object URL for a download stays valid before `URL.revokeObjectURL` frees
/// it. Revoking synchronously races with browsers starting the download fetch, and iOS
/// Safari shows a confirmation sheet before fetching the `blob:` URL; 60 seconds gives
/// the user time to confirm while still releasing the blob memory afterwards.
pub const REVOKE_DELAY: Duration = Duration::from_secs(60);

/// Maximum number of completed-download `blob:` URLs retained concurrently while waiting
/// for [`REVOKE_DELAY`]. Back-to-back saves evict and revoke the oldest URL early so
/// multiple 50–100 MB downloads cannot stay pinned in memory at once.
pub const MAX_PENDING_DOWNLOAD_URLS: usize = 2;

/// Bounded FIFO tracker for pending download `blob:` URLs waiting on [`REVOKE_DELAY`].
///
/// Intentionally does not implement `Debug` so object URLs never appear in logs.
pub struct PendingDownloadUrls<U> {
    next_id: u64,
    entries: VecDeque<(u64, U)>,
    max: usize,
}

impl<U> Default for PendingDownloadUrls<U> {
    fn default() -> Self {
        Self::with_limit(MAX_PENDING_DOWNLOAD_URLS)
    }
}

impl<U> PendingDownloadUrls<U> {
    pub fn with_limit(max: usize) -> Self {
        Self {
            next_id: 1,
            entries: VecDeque::new(),
            max: max.max(1),
        }
    }

    /// Registers `url` and returns `(id, evicted)` where `evicted` contains any oldest
    /// URL(s) displaced past the cap that must be revoked immediately.
    pub fn push(&mut self, url: U) -> (u64, Vec<U>) {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.entries.push_back((id, url));
        let mut evicted = Vec::new();
        while self.entries.len() > self.max {
            if let Some((_, old)) = self.entries.pop_front() {
                evicted.push(old);
            }
        }
        (id, evicted)
    }

    /// Removes and returns the URL for `id` if it has not already been evicted or cleared.
    pub fn take(&mut self, id: u64) -> Option<U> {
        let pos = self
            .entries
            .iter()
            .position(|(entry_id, _)| *entry_id == id)?;
        self.entries.remove(pos).map(|(_, url)| url)
    }

    /// Drains every pending URL (on logout or shell stop) so all blobs are revoked.
    pub fn drain_all(&mut self) -> Vec<U> {
        self.entries.drain(..).map(|(_, url)| url).collect()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Attributes of the hidden `<input type="file">` for an `OsRequest::PickFiles`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerAttrs {
    /// Value for `accept`, or `None` to remove the attribute and allow any file.
    pub accept: Option<&'static str>,
    /// Whether the picker allows choosing several files at once.
    pub multiple: bool,
}

/// Attributes for `<input type="file">` from `OsRequest::PickFiles`.
pub fn picker_attrs(images_only: bool, multiple: bool) -> PickerAttrs {
    PickerAttrs {
        accept: images_only.then_some(IMAGE_ACCEPT),
        multiple,
    }
}

/// Whether a browser `File` (whose `size` is a JS `f64`) may be read into memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeDecision {
    /// Within the limit: safe to read via `File.arrayBuffer()`.
    Read(u64),
    /// Strictly above the limit: report `Picked::TooLarge` without reading bytes.
    TooLarge(u64),
    /// Non-finite (`NaN`, `±Infinity`) or negative: invalid metadata, never read.
    Invalid,
}

/// Checks `File.size` before calling `File.arrayBuffer()`, against `limit` (what the app
/// sends of one file, `App::send_limit`).
///
/// Anything strictly above `limit` is refused without reading it; non-finite or
/// negative values are marked invalid so a malformed `File` is never read either.
pub fn check_size(size: f64, limit: u64) -> SizeDecision {
    if !size.is_finite() || size < 0.0 {
        return SizeDecision::Invalid;
    }
    if size > limit as f64 {
        let reported = if size >= u64::MAX as f64 {
            u64::MAX
        } else {
            (size.ceil() as u64).max(limit.saturating_add(1))
        };
        return SizeDecision::TooLarge(reported);
    }
    SizeDecision::Read(size.trunc() as u64)
}

/// Maximum cumulative bytes read whole (`File.arrayBuffer()`) into wasm memory across a
/// browser file batch and already-waiting composer attachments. Any further file within
/// `App::send_limit` spills over to `Source::Picked` (read in 2 MiB slices on upload).
pub const MAX_WHOLE_BATCH_BYTES: u64 = matrix_rat_engine::engine::BIG_FILE;

/// Leading byte prefix read from a `File` via `Blob.slice(0, ..)` to inspect image
/// headers and build browser-side thumbnails before reading the full file into wasm.
pub const IMAGE_HEADER_SLICE_BYTES: u64 = 256 * 1024;

/// Whether a file of `size` bytes (within what the app sends) is read into memory whole:
/// up to `BIG_FILE` (20 MB). A larger one is not read here at all: the page holds
/// it (`PickedFile`), and the app reads it in slices as it sends it.
pub fn read_whole(size: u64) -> bool {
    size <= matrix_rat_engine::engine::BIG_FILE
}

/// Cumulative byte budget deciding whether each file in a picked/dropped/pasted batch
/// may be read whole into wasm memory or should spill over to `Source::Picked`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchMemoryBudget {
    used: u64,
    limit: u64,
}

impl BatchMemoryBudget {
    /// Creates a budget initialized with `existing_bytes` already held in memory by
    /// pending/in-flight browser attachments.
    pub fn new(existing_bytes: u64) -> Self {
        Self {
            used: existing_bytes,
            limit: MAX_WHOLE_BATCH_BYTES,
        }
    }

    /// Returns `true` and reserves `size` bytes if a file of `size` bytes fits both the
    /// single-file [`read_whole`] threshold and the cumulative batch budget; otherwise
    /// returns `false` so the caller keeps it as `Source::Picked` without calling
    /// `File.arrayBuffer()`.
    pub fn take_whole(&mut self, size: u64) -> bool {
        if !read_whole(size) {
            return false;
        }
        let next = self.used.saturating_add(size);
        if next > self.limit {
            return false;
        }
        self.used = next;
        true
    }

    /// Bytes currently accounted for against the budget.
    pub fn used(&self) -> u64 {
        self.used
    }
}

/// Whether an actual byte count returned by `arrayBuffer()` exceeds `limit` (as for
/// [`check_size`]). Checked before copying JS bytes into WASM linear memory in case a
/// file grew or misreported its size.
pub fn exceeds_limit(len: u64, limit: u64) -> bool {
    len > limit
}

/// Name to hand to the engine for a picked, pasted or dropped file.
///
/// Real file names are passed through as-is (the engine cleans paths and control
/// characters in `upload::bytes_name`). When the browser gives an empty name — common
/// for pasted screenshots — a fallback name is derived from the MIME essence.
pub fn file_name(raw_name: &str, mime: &str) -> String {
    if !raw_name.trim().is_empty() {
        return raw_name.to_owned();
    }
    let essence = mime.split(';').next().unwrap_or("").trim();
    let fallback = match essence.to_ascii_lowercase().as_str() {
        "image/png" => "image.png",
        "image/jpeg" => "image.jpg",
        "image/gif" => "image.gif",
        "image/webp" => "image.webp",
        "image/avif" => "image.avif",
        "image/bmp" => "image.bmp",
        "text/plain" => "paste.txt",
        "application/pdf" => "file.pdf",
        _ => "file",
    };
    fallback.to_owned()
}

/// Whether a `DragEvent`'s `dataTransfer.types` includes files (so `dragover` /
/// `dragenter` sets `dropEffect` to `"copy"` rather than `"none"`).
pub fn has_files_type<'a>(types: impl IntoIterator<Item = &'a str>) -> bool {
    types.into_iter().any(|kind| kind == "Files")
}

/// `dataTransfer.dropEffect` during `dragenter` / `dragover`: `"copy"` for files,
/// `"none"` otherwise (navigation is still prevented via `preventDefault`).
pub fn drop_effect(has_files: bool) -> &'static str {
    if has_files { "copy" } else { "none" }
}

/// Safe non-empty download filename for `<a download>`. The engine already cleans names
/// with `files::safe_name`; this guards against an empty string.
pub fn download_name(name: &str) -> &str {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        "attachment"
    } else {
        trimmed
    }
}

/// Safe non-empty MIME type for a download `Blob`. The engine already picks a safe MIME
/// type with `upload::download_mime`; this guards against an empty string.
pub fn download_mime(mime: &str) -> &str {
    let trimmed = mime.trim();
    if trimmed.is_empty() {
        "application/octet-stream"
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use matrix_rat_engine::engine::{BIG_FILE, BROWSER_SEND_LIMIT, LARGE_FILE};

    use super::*;

    #[test]
    fn picker_attributes_follow_images_only_and_multiple() {
        assert_eq!(
            picker_attrs(false, true),
            PickerAttrs {
                accept: None,
                multiple: true,
            }
        );
        assert_eq!(
            picker_attrs(true, false),
            PickerAttrs {
                accept: Some("image/*"),
                multiple: false,
            }
        );
        assert_eq!(
            picker_attrs(true, true),
            PickerAttrs {
                accept: Some("image/*"),
                multiple: true,
            }
        );
        assert_eq!(
            picker_attrs(false, false),
            PickerAttrs {
                accept: None,
                multiple: false,
            }
        );
    }

    #[test]
    fn size_check_enforces_large_file_boundary_and_rejects_bad_numbers() {
        let check = |size| check_size(size, LARGE_FILE);
        assert_eq!(check(0.0), SizeDecision::Read(0));
        assert_eq!(check(-0.0), SizeDecision::Read(0));
        assert_eq!(check(1.0), SizeDecision::Read(1));
        assert_eq!(check(LARGE_FILE as f64), SizeDecision::Read(LARGE_FILE));
        assert_eq!(
            check((LARGE_FILE + 1) as f64),
            SizeDecision::TooLarge(LARGE_FILE + 1)
        );
        // A fractional value just above the limit still rounds up strictly above it.
        assert_eq!(
            check(LARGE_FILE as f64 + 0.5),
            SizeDecision::TooLarge(LARGE_FILE + 1)
        );
        assert_eq!(check(150_000_000.0), SizeDecision::TooLarge(150_000_000));
        assert_eq!(check(1e30), SizeDecision::TooLarge(u64::MAX));
        assert_eq!(check(f64::NAN), SizeDecision::Invalid);
        assert_eq!(check(f64::INFINITY), SizeDecision::Invalid);
        assert_eq!(check(f64::NEG_INFINITY), SizeDecision::Invalid);
        assert_eq!(check(-1.0), SizeDecision::Invalid);
    }

    /// The browser's limit (100 MiB, on a phone as on a computer): a 70 MB file is taken,
    /// a 105 MB one is not; a server's smaller limit holds where it is the limit.
    #[test]
    fn size_check_holds_to_the_browsers_limit() {
        assert_eq!(
            check_size(BROWSER_SEND_LIMIT as f64, BROWSER_SEND_LIMIT),
            SizeDecision::Read(BROWSER_SEND_LIMIT)
        );
        assert_eq!(
            check_size(BROWSER_SEND_LIMIT as f64 + 0.5, BROWSER_SEND_LIMIT),
            SizeDecision::TooLarge(BROWSER_SEND_LIMIT + 1)
        );
        assert_eq!(
            check_size(70_000_000.0, BROWSER_SEND_LIMIT),
            SizeDecision::Read(70_000_000)
        );
        assert_eq!(
            check_size(105_000_000.0, BROWSER_SEND_LIMIT),
            SizeDecision::TooLarge(105_000_000)
        );
        assert_eq!(
            check_size(70_000_000.0, 64_000_000),
            SizeDecision::TooLarge(70_000_000)
        );
        assert_eq!(
            check_size(1.0, u64::MAX),
            SizeDecision::Read(1),
            "no limit overflows"
        );
    }

    #[test]
    fn exceeds_limit_matches_the_boundary() {
        assert!(!exceeds_limit(0, LARGE_FILE));
        assert!(!exceeds_limit(LARGE_FILE, LARGE_FILE));
        assert!(exceeds_limit(LARGE_FILE + 1, LARGE_FILE));
        assert!(!exceeds_limit(BROWSER_SEND_LIMIT, BROWSER_SEND_LIMIT));
        assert!(exceeds_limit(BROWSER_SEND_LIMIT + 1, BROWSER_SEND_LIMIT));
    }

    /// Up to 20 MB a file is read whole (and goes through the send queue); a larger one is
    /// held by the page and read in slices as it is sent (1.6.1: 50 MB before, the user's
    /// decision after a 79 MB upload from an iPhone).
    #[test]
    fn only_files_up_to_big_file_are_read_whole() {
        assert_eq!(BIG_FILE, 20_000_000);
        assert!(read_whole(0));
        assert!(read_whole(BIG_FILE));
        assert!(!read_whole(BIG_FILE + 1));
        assert!(!read_whole(30_000_000));
        assert!(!read_whole(50_000_000));
        assert!(!read_whole(70_000_000));
    }

    #[test]
    fn batch_memory_budget_spills_multi_file_overflow_to_picked() {
        let mut budget = BatchMemoryBudget::new(0);
        // Four 5 MB photos fit inside the 20 MB whole-read budget.
        for i in 1..=4 {
            assert!(budget.take_whole(5_000_000), "file {i} should fit");
        }
        assert_eq!(budget.used(), 20_000_000);
        // The 5th 5 MB photo spills to `Source::Picked` instead of growing wasm RAM.
        assert!(!budget.take_whole(5_000_000));
        assert_eq!(budget.used(), 20_000_000);

        // Pre-existing composer bytes reduce the remaining room for new batches.
        let mut partial = BatchMemoryBudget::new(15_000_000);
        assert!(!partial.take_whole(6_000_000));
        assert!(partial.take_whole(5_000_000));
        assert!(!partial.take_whole(1));

        // Files above BIG_FILE never read whole even on an empty budget.
        let mut fresh = BatchMemoryBudget::new(0);
        assert!(!fresh.take_whole(BIG_FILE + 1));
        assert_eq!(fresh.used(), 0);
    }

    #[test]
    fn unnamed_files_get_a_name_from_their_mime_type() {
        // Real names are preserved verbatim for the engine to clean.
        assert_eq!(file_name("report.pdf", "application/pdf"), "report.pdf");
        assert_eq!(
            file_name("../holiday/beach.png", "image/png"),
            "../holiday/beach.png"
        );
        // Empty or blank names (e.g. pasted screenshots) fall back by MIME essence.
        for (mime, expected) in [
            ("image/png", "image.png"),
            ("IMAGE/PNG; charset=binary", "image.png"),
            ("image/jpeg", "image.jpg"),
            ("image/gif", "image.gif"),
            ("image/webp", "image.webp"),
            ("image/avif", "image.avif"),
            ("image/bmp", "image.bmp"),
            ("text/plain; charset=utf-8", "paste.txt"),
            ("application/pdf", "file.pdf"),
            ("application/octet-stream", "file"),
            ("", "file"),
        ] {
            assert_eq!(file_name("", mime), expected, "{mime}");
            assert_eq!(file_name("   ", mime), expected, "blank {mime}");
        }
    }

    #[test]
    fn drag_types_recognise_files_only() {
        assert!(has_files_type(["Files"]));
        assert!(has_files_type(["text/plain", "Files"]));
        assert!(!has_files_type(["text/plain", "text/uri-list"]));
        assert!(!has_files_type(std::iter::empty::<&str>()));
        // HTML Drag and Drop specifies the exact token "Files".
        assert!(!has_files_type(["files"]));
        assert_eq!(drop_effect(true), "copy");
        assert_eq!(drop_effect(false), "none");
    }

    #[test]
    fn download_defaults_cover_empty_name_or_mime() {
        assert_eq!(download_name("report.pdf"), "report.pdf");
        assert_eq!(download_name(""), "attachment");
        assert_eq!(download_name("   "), "attachment");
        assert_eq!(download_mime("text/markdown"), "text/markdown");
        assert_eq!(download_mime(""), "application/octet-stream");
        assert_eq!(download_mime("  "), "application/octet-stream");
    }

    #[test]
    fn pending_download_urls_cap_evicts_oldest_and_deduplicates_revoke() {
        let mut pending: PendingDownloadUrls<&'static str> = PendingDownloadUrls::default();
        assert_eq!(MAX_PENDING_DOWNLOAD_URLS, 2);

        let (id1, evicted1) = pending.push("blob:one");
        assert!(evicted1.is_empty());
        let (id2, evicted2) = pending.push("blob:two");
        assert!(evicted2.is_empty());
        assert_eq!(pending.len(), 2);

        // A third download evicts the oldest URL immediately instead of holding all three.
        let (id3, evicted3) = pending.push("blob:three");
        assert_eq!(evicted3, vec!["blob:one"]);
        assert_eq!(pending.len(), 2);

        // Late 60s timer for the already-evicted first URL is a no-op.
        assert_eq!(pending.take(id1), None);
        // Active URLs can be taken once when their timer fires.
        assert_eq!(pending.take(id2), Some("blob:two"));
        assert_eq!(pending.take(id2), None);
        assert_eq!(pending.len(), 1);

        // Logout / stop drains everything remaining.
        assert_eq!(pending.drain_all(), vec!["blob:three"]);
        assert_eq!(pending.take(id3), None);
        assert!(pending.is_empty());
    }
}
