//! Pure rules for files in the browser (docs/developers/WEB-PHASE-2.md §4): picker attributes,
//! pre-read size checks against what the app sends (`App::send_limit`: 100 MiB, or the
//! server's limit where that is smaller) and what it reads whole ([`read_whole`]),
//! fallback names for unnamed pasted files, drag-type detection and download defaults.
//! Tested natively in `cargo test --workspace`.

use std::collections::VecDeque;
use std::time::Duration;

/// Generation-guarded count of files currently being read across queued batches.
/// Clearing on logout bumps `generation` so an already-running batch from an earlier
/// session can never subtract from a newer session's count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadingCounter {
    remaining: usize,
    generation: u64,
}

impl ReadingCounter {
    /// Adds `count` files to the active reading count and returns `(generation, total)`.
    pub fn add(&mut self, count: usize) -> (u64, usize) {
        self.remaining = self.remaining.saturating_add(count);
        (self.generation, self.remaining)
    }

    /// Subtracts `count` files for `generation`. Returns `Some(next)` only when
    /// `generation` is still current and the count actually changed.
    pub fn sub(&mut self, generation: u64, count: usize) -> Option<usize> {
        if self.generation != generation {
            return None;
        }
        let prev = self.remaining;
        let next = prev.saturating_sub(count);
        self.remaining = next;
        (next != prev).then_some(next)
    }

    /// Clears the count on logout/stop and invalidates any in-flight batch guards.
    pub fn clear(&mut self) {
        self.remaining = 0;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Resets any leftover non-zero count once the batch queue drains completely.
    pub fn finish_idle(&mut self) -> Option<usize> {
        let prev = std::mem::replace(&mut self.remaining, 0);
        (prev != 0).then_some(0)
    }
}

/// The `accept` attribute when the app asks for pictures only (avatars).
pub const IMAGE_ACCEPT: &str = "image/*";

/// How long an object URL for a download stays valid before `URL.revokeObjectURL` frees
/// it. Revoking synchronously races with browsers starting the download fetch, and iOS
/// Safari shows a confirmation sheet before fetching the `blob:` URL; 60 seconds gives
/// the user time to confirm while still releasing the blob memory afterwards.
pub const REVOKE_DELAY: Duration = Duration::from_secs(60);

/// Maximum cumulative byte size of completed-download `blob:` URLs retained concurrently
/// on phones while waiting for [`REVOKE_DELAY`]. Desktop uses [`max_pending_download_bytes`]
/// (250 MB) matching [`matrix_rat_engine::engine::browser_download_limit`].
pub const MAX_PENDING_DOWNLOAD_BYTES: u64 = matrix_rat_engine::engine::LARGE_FILE;

/// Platform-scaled byte ceiling for pending download `blob:` URLs (`100 MB` on phones,
/// `250 MB` on desktop, matching [`matrix_rat_engine::engine::browser_download_limit`];
/// `downloads N4`).
pub const fn max_pending_download_bytes(phone: bool) -> u64 {
    matrix_rat_engine::engine::browser_download_limit(phone)
}

/// Safety ceiling on concurrent pending download URLs for many tiny files.
pub const MAX_PENDING_DOWNLOAD_URLS: usize = 16;

/// Byte- and count-bounded FIFO tracker for pending download `blob:` URLs waiting on
/// [`REVOKE_DELAY`].
///
/// Intentionally does not implement `Debug` so object URLs never appear in logs.
pub struct PendingDownloadUrls<U> {
    next_id: u64,
    entries: VecDeque<(u64, U, u64)>,
    total_bytes: u64,
    max_bytes: u64,
    max_count: usize,
}

impl<U> Default for PendingDownloadUrls<U> {
    fn default() -> Self {
        Self::with_limits(MAX_PENDING_DOWNLOAD_BYTES, MAX_PENDING_DOWNLOAD_URLS)
    }
}

impl<U> PendingDownloadUrls<U> {
    pub fn for_platform(phone: bool) -> Self {
        Self::with_limits(max_pending_download_bytes(phone), MAX_PENDING_DOWNLOAD_URLS)
    }

    pub fn with_limits(max_bytes: u64, max_count: usize) -> Self {
        Self {
            next_id: 1,
            entries: VecDeque::new(),
            total_bytes: 0,
            max_bytes: max_bytes.max(1),
            max_count: max_count.max(1),
        }
    }

    /// Updates the platform byte ceiling (e.g. when switching between phone/desktop
    /// pointer classes) without revoking already-pending downloads prematurely.
    pub fn set_max_bytes(&mut self, max_bytes: u64) {
        self.max_bytes = max_bytes.max(1);
    }

    /// Registers `url` (backed by a `bytes`-sized blob) and returns `(id, evicted)` where
    /// `evicted` contains any oldest URL(s) displaced past the byte or count cap that
    /// must be revoked immediately. The newly pushed URL is always kept.
    ///
    /// Small newcomers (`< BIG_FILE`, 20 MB) get a `BIG_FILE` headroom above `max_bytes`
    /// so saving a small attachment never immediately revokes a recent unread big download
    /// (e.g. a 99 MB save followed by a 2 MB save on a phone, or a 150 MB desktop save
    /// followed by a 10 kB save), while two large saves (`>= BIG_FILE`) immediately evict
    /// the older large blob (`downloads N4`).
    pub fn push(&mut self, url: U, bytes: u64) -> (u64, Vec<U>) {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.entries.push_back((id, url, bytes));
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        let byte_limit = if bytes >= matrix_rat_engine::engine::BIG_FILE {
            self.max_bytes
        } else {
            self.max_bytes
                .saturating_add(matrix_rat_engine::engine::BIG_FILE)
        };
        let mut evicted = Vec::new();
        while self.entries.len() > 1
            && (self.total_bytes > byte_limit || self.entries.len() > self.max_count)
        {
            if let Some((_, old, old_bytes)) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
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
            .position(|(entry_id, _, _)| *entry_id == id)?;
        self.entries.remove(pos).map(|(_, url, bytes)| {
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
            url
        })
    }

    /// Drains every pending URL (on logout or shell stop) so all blobs are revoked.
    pub fn drain_all(&mut self) -> Vec<U> {
        self.total_bytes = 0;
        self.entries.drain(..).map(|(_, url, _)| url).collect()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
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

/// Outcome of probing a leading [`IMAGE_HEADER_SLICE_BYTES`] header slice before reading
/// a file whole into wasm memory (`H3-7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderProbe {
    /// Header was parsed (thumbnail extracted, thumbnail not needed, or browser decode
    /// failed/timed out). Never retry with the full file resident in wasm memory.
    Resolved,
    /// Image header was not found inside the leading 256 KiB slice (e.g. JPEG with large
    /// APPn metadata before SOF); retry once on full bytes if the file is larger than
    /// [`IMAGE_HEADER_SLICE_BYTES`].
    HeaderMissing,
}

/// Maps the engine's leading-slice probe result to an optional target thumbnail box and
/// whether a full-file header retry is warranted once bytes are in memory.
pub fn classify_header_probe(
    probe: matrix_rat_engine::engine::SmallVersionProbe,
) -> (
    Option<matrix_rat_engine::engine::SmallVersionBox>,
    HeaderProbe,
) {
    match probe {
        matrix_rat_engine::engine::SmallVersionProbe::NeedsResize(wanted) => {
            (Some(wanted), HeaderProbe::Resolved)
        }
        matrix_rat_engine::engine::SmallVersionProbe::FitsBox
        | matrix_rat_engine::engine::SmallVersionProbe::Unsupported => {
            (None, HeaderProbe::Resolved)
        }
        matrix_rat_engine::engine::SmallVersionProbe::HeaderIncomplete => {
            (None, HeaderProbe::HeaderMissing)
        }
    }
}

/// Whether `read_batch` should fall back to scanning full in-memory bytes for a small
/// version box: only when the pre-read 256 KiB probe missed the header and the
/// file is actually larger than 256 KiB.
pub fn should_retry_image_small(probe: HeaderProbe, is_video: bool, data_len: u64) -> bool {
    !is_video && probe == HeaderProbe::HeaderMissing && data_len > IMAGE_HEADER_SLICE_BYTES
}

/// Returns the live in-memory attachment byte count when the app can be borrowed,
/// or `u64::MAX` when the app is busy so incoming files spill safely rather than
/// being read whole and later refused.
pub fn fail_closed_pending_bytes(borrowed: Option<u64>) -> u64 {
    borrowed.unwrap_or(u64::MAX)
}

/// Refreshes a batch budget with the latest in-memory pending byte count (failing closed
/// when the app cannot be borrowed) and decides whether `size` may be read whole.
pub fn resync_and_take_whole(
    budget: &mut BatchMemoryBudget,
    live_existing: Option<u64>,
    size: u64,
    picking_avatar: bool,
) -> bool {
    budget.sync_existing(fail_closed_pending_bytes(live_existing));
    budget.take_whole(size, picking_avatar)
}

/// Cumulative byte budget deciding whether each file in a picked/dropped/pasted batch
/// may be read whole into wasm memory or should spill over to `Source::Picked`.
///
/// Monotonic once a file spills (`spilled = true`) so smaller files later in the same
/// batch spill too rather than overtaking earlier spilled files (`H3-2`), supports live
/// re-syncing of `existing` bytes before each `arrayBuffer()` (`H3-4`), and in
/// avatar-picker mode reads at most ONE single-file picture (0 if the batch has `> 1`
/// file, since `App::on_files` refuses multi-file avatar picks outright; `uploads N2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchMemoryBudget {
    existing: u64,
    batch_read: u64,
    limit: u64,
    spilled: bool,
    batch_len: usize,
    avatar_read: bool,
}

impl BatchMemoryBudget {
    /// Creates a budget initialized with `existing_bytes` already held in memory by
    /// pending/in-flight browser attachments for a batch of `batch_len` files.
    pub fn new(existing_bytes: u64, batch_len: usize) -> Self {
        Self {
            existing: existing_bytes,
            batch_read: 0,
            limit: MAX_WHOLE_BATCH_BYTES,
            spilled: false,
            batch_len,
            avatar_read: false,
        }
    }

    /// Refreshes the live count of bytes held in wasm memory by other pending/in-flight
    /// attachments (e.g. a voice note that finished while a previous file's thumbnail was
    /// extracting; `H3-4`).
    pub fn sync_existing(&mut self, live_existing: u64) {
        self.existing = live_existing;
    }

    /// Returns `true` and reserves `size` bytes if a file of `size` bytes fits both the
    /// single-file [`read_whole`] threshold and the cumulative batch budget; otherwise
    /// returns `false` so the caller keeps it as `Source::Picked` without calling
    /// `File.arrayBuffer()`.
    ///
    /// In avatar-picker mode (`picking_avatar == true`), multi-file batches (`batch_len > 1`)
    /// read **0** files whole, and a single-file pick reads at most ONE `<= BIG_FILE`
    /// picture whole (still accounted in `batch_read`; `uploads N2`).
    pub fn take_whole(&mut self, size: u64, picking_avatar: bool) -> bool {
        if !read_whole(size) {
            self.spilled = true;
            return false;
        }
        if picking_avatar {
            if self.batch_len > 1 || self.avatar_read || size > self.limit {
                self.spilled = true;
                return false;
            }
            self.avatar_read = true;
            self.batch_read = self.batch_read.saturating_add(size);
            return true;
        }
        if self.spilled {
            return false;
        }
        let next = self.used().saturating_add(size);
        if next > self.limit {
            self.spilled = true;
            return false;
        }
        self.batch_read = self.batch_read.saturating_add(size);
        true
    }

    /// Releases a reservation when a file grew past [`read_whole`] between `File.size()`
    /// and `arrayBuffer()` and was spilled without copying into wasm memory.
    pub fn release_grown_spill(&mut self, reserved_size: u64) {
        self.batch_read = self.batch_read.saturating_sub(reserved_size);
        self.spilled = true;
    }

    /// Bytes currently accounted for against the budget (`existing + batch_read`).
    pub fn used(&self) -> u64 {
        self.existing.saturating_add(self.batch_read)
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
    fn batch_memory_budget_spills_multi_file_overflow_monotonically_and_handles_live_resync() {
        let mut budget = BatchMemoryBudget::new(0, 5);
        // Four 5 MB photos fit inside the 20 MB whole-read budget.
        for i in 1..=4 {
            assert!(budget.take_whole(5_000_000, false), "file {i} should fit");
        }
        assert_eq!(budget.used(), 20_000_000);
        // The 5th 5 MB photo spills to `Source::Picked` instead of growing wasm RAM.
        assert!(!budget.take_whole(5_000_000, false));
        assert_eq!(budget.used(), 20_000_000);

        // Monotonic spill: once a file in a batch spills, a smaller file after it also
        // spills so pick order is preserved without overtaking (`H3-2`).
        let mut partial = BatchMemoryBudget::new(15_000_000, 2);
        assert!(!partial.take_whole(6_000_000, false));
        assert!(!partial.take_whole(1_000_000, false));

        // Live re-sync: a concurrent voice note (15 MB) arriving mid-batch causes the
        // next 6 MB file to spill instead of reading whole and being dropped (`H3-4`).
        let mut live = BatchMemoryBudget::new(0, 2);
        assert!(live.take_whole(4_000_000, false));
        live.sync_existing(15_000_000);
        assert_eq!(live.used(), 19_000_000);
        assert!(!live.take_whole(6_000_000, false));

        // Fail-closed existing = u64::MAX (when app borrow fails) always spills non-avatar files.
        let mut closed = BatchMemoryBudget::new(u64::MAX, 1);
        assert!(!closed.take_whole(1024, false));

        // Avatar mode (`uploads N2`):
        // - multi-file batch (> 1 file) reads 0 files whole (never reads 25 photos uncapped!).
        let mut multi_avatar = BatchMemoryBudget::new(0, 2);
        assert!(!multi_avatar.take_whole(5_000_000, true));
        assert!(!multi_avatar.take_whole(5_000_000, true));
        assert_eq!(multi_avatar.used(), 0);

        // - single-file avatar pick reads at most ONE <= BIG_FILE picture whole, accounts
        //   for it in `batch_read`, and refuses any second avatar read or > BIG_FILE.
        let mut single_avatar = BatchMemoryBudget::new(0, 1);
        assert!(single_avatar.take_whole(5_000_000, true));
        assert_eq!(single_avatar.used(), 5_000_000);
        assert!(
            !single_avatar.take_whole(5_000_000, true),
            "avatar mode must never read a second file whole"
        );
        let mut huge_avatar = BatchMemoryBudget::new(0, 1);
        assert!(!huge_avatar.take_whole(BIG_FILE + 1, true));
        // Even with composer full (`existing = u64::MAX`), a single <= BIG_FILE avatar fits.
        let mut single_over_full = BatchMemoryBudget::new(u64::MAX, 1);
        assert!(single_over_full.take_whole(BIG_FILE, true));
        assert!(!single_over_full.take_whole(1024, true));

        // Grown-past-BIG_FILE release frees the reservation and marks the batch spilled.
        let mut grown = BatchMemoryBudget::new(0, 2);
        assert!(grown.take_whole(10_000_000, false));
        assert_eq!(grown.used(), 10_000_000);
        grown.release_grown_spill(10_000_000);
        assert_eq!(grown.used(), 0);
        assert!(!grown.take_whole(1_000, false));
    }

    #[test]
    fn image_small_retry_only_runs_when_header_missing_past_slice_cap() {
        assert!(!should_retry_image_small(
            HeaderProbe::Resolved,
            false,
            10_000_000
        ));
        assert!(!should_retry_image_small(
            HeaderProbe::HeaderMissing,
            true,
            10_000_000
        ));
        assert!(!should_retry_image_small(
            HeaderProbe::HeaderMissing,
            false,
            IMAGE_HEADER_SLICE_BYTES
        ));
        assert!(should_retry_image_small(
            HeaderProbe::HeaderMissing,
            false,
            IMAGE_HEADER_SLICE_BYTES + 1
        ));
    }

    #[test]
    fn classify_header_probe_maps_incomplete_headers_to_retryable_missing() {
        use matrix_rat_engine::engine::{SmallVersionBox, SmallVersionProbe};

        let wanted = SmallVersionBox {
            width: 800,
            height: 600,
            original: (2400, 1800),
            alpha: false,
        };
        assert_eq!(
            classify_header_probe(SmallVersionProbe::NeedsResize(wanted)),
            (Some(wanted), HeaderProbe::Resolved)
        );
        assert_eq!(
            classify_header_probe(SmallVersionProbe::FitsBox),
            (None, HeaderProbe::Resolved)
        );
        assert_eq!(
            classify_header_probe(SmallVersionProbe::Unsupported),
            (None, HeaderProbe::Resolved)
        );
        let (box_opt, probe) = classify_header_probe(SmallVersionProbe::HeaderIncomplete);
        assert_eq!(box_opt, None);
        assert_eq!(probe, HeaderProbe::HeaderMissing);
        assert!(should_retry_image_small(
            probe,
            false,
            IMAGE_HEADER_SLICE_BYTES + 1
        ));
        assert!(!should_retry_image_small(
            classify_header_probe(SmallVersionProbe::Unsupported).1,
            false,
            IMAGE_HEADER_SLICE_BYTES + 1
        ));
    }

    #[test]
    fn resync_and_fail_closed_spills_on_concurrent_growth_or_busy_borrow() {
        assert_eq!(fail_closed_pending_bytes(Some(123)), 123);
        assert_eq!(fail_closed_pending_bytes(None), u64::MAX);

        // File 1 fits under 20 MB, then a concurrent attachment grows live pending bytes
        // to 15 MB before file 2 (8 MB) is read -> resync forces file 2 to spill.
        let mut budget = BatchMemoryBudget::new(0, 3);
        assert!(resync_and_take_whole(
            &mut budget,
            Some(0),
            6 * 1024 * 1024,
            false
        ));
        assert!(!resync_and_take_whole(
            &mut budget,
            Some(15 * 1024 * 1024),
            8 * 1024 * 1024,
            false
        ));

        // When the app cannot be borrowed (`None`), resync fails closed to `u64::MAX` so
        // even a 1 KiB file spills rather than risking an unbounded in-memory copy.
        let mut busy_budget = BatchMemoryBudget::new(0, 1);
        assert!(!resync_and_take_whole(&mut busy_budget, None, 1024, false));

        // A file for the composer respects the live pending bytes and spills instead of
        // being read whole.
        let mut for_the_composer = BatchMemoryBudget::new(0, 1);
        assert!(!resync_and_take_whole(
            &mut for_the_composer,
            Some(MAX_WHOLE_BATCH_BYTES),
            2048,
            false
        ));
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
    fn pending_download_urls_cap_evicts_by_bytes_without_revoking_small_saves() {
        let mut pending: PendingDownloadUrls<&'static str> = PendingDownloadUrls::default();
        assert_eq!(
            MAX_PENDING_DOWNLOAD_BYTES,
            matrix_rat_engine::engine::LARGE_FILE
        );

        // Three small files fit comfortably under the byte cap: none is evicted early.
        let (s1, ev) = pending.push("blob:small-1", 10_000);
        assert!(ev.is_empty());
        let (s2, ev) = pending.push("blob:small-2", 10_000);
        assert!(ev.is_empty());
        let (s3, ev) = pending.push("blob:small-3", 10_000);
        assert!(ev.is_empty());
        assert_eq!(pending.len(), 3);
        assert_eq!(pending.total_bytes(), 30_000);

        // A 100 MB save evicts the oldest entries so total stays <= 100 MB (new save kept).
        let (b1, ev) = pending.push("blob:big-1", MAX_PENDING_DOWNLOAD_BYTES);
        assert_eq!(ev, vec!["blob:small-1", "blob:small-2", "blob:small-3"]);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending.total_bytes(), MAX_PENDING_DOWNLOAD_BYTES);
        assert_eq!(pending.take(s1), None);
        assert_eq!(pending.take(s2), None);
        assert_eq!(pending.take(s3), None);

        // A second large download immediately evicts the first large one instead of holding 200 MB.
        let (b2, ev) = pending.push("blob:big-2", 60_000_000);
        assert_eq!(ev, vec!["blob:big-1"]);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending.total_bytes(), 60_000_000);
        assert_eq!(pending.take(b1), None);

        // Active URLs can be taken once when their timer fires, updating total_bytes.
        let (s4, ev) = pending.push("blob:small-4", 5_000);
        assert!(ev.is_empty());
        assert_eq!(pending.take(b2), Some("blob:big-2"));
        assert_eq!(pending.take(b2), None);
        assert_eq!(pending.total_bytes(), 5_000);

        // Logout / stop drains everything remaining.
        assert_eq!(pending.drain_all(), vec!["blob:small-4"]);
        assert_eq!(pending.take(s4), None);
        assert!(pending.is_empty());
        assert_eq!(pending.total_bytes(), 0);
    }

    /// Discriminates `downloads N4`:
    /// - desktop 150 MB save followed by 10 kB save keeps the 150 MB URL alive;
    /// - phone 99 MB save followed by 2 MB save keeps the 99 MB URL alive;
    /// - two large saves (`>= BIG_FILE`) still evict the older one immediately.
    #[test]
    fn pending_download_urls_scales_with_platform_and_protects_recent_big_downloads() {
        // Desktop (250 MB cap): 150 MB video + 10 kB PDF keeps both alive.
        let mut desktop: PendingDownloadUrls<&'static str> =
            PendingDownloadUrls::for_platform(false);
        assert_eq!(max_pending_download_bytes(false), 250_000_000);
        let (d_big, ev) = desktop.push("blob:desk-150mb", 150_000_000);
        assert!(ev.is_empty());
        let (d_small, ev) = desktop.push("blob:desk-10kb", 10_000);
        assert!(
            ev.is_empty(),
            "10 kB save must not revoke 150 MB desktop URL"
        );
        assert_eq!(desktop.len(), 2);
        // A second large desktop download (150 MB) pushes past 250 MB and evicts the first.
        let (_d_big2, ev) = desktop.push("blob:desk-150mb-2", 150_000_000);
        assert_eq!(ev, vec!["blob:desk-150mb"]);
        assert_eq!(desktop.take(d_big), None);
        assert_eq!(desktop.take(d_small), Some("blob:desk-10kb"));

        // Phone (100 MB cap): 99 MB video + 2 MB attachment keeps the 99 MB URL alive.
        let mut phone: PendingDownloadUrls<&'static str> = PendingDownloadUrls::for_platform(true);
        assert_eq!(max_pending_download_bytes(true), 100_000_000);
        let (p_big, ev) = phone.push("blob:phone-99mb", 99_000_000);
        assert!(ev.is_empty());
        let (_p_small, ev) = phone.push("blob:phone-2mb", 2_000_000);
        assert!(ev.is_empty(), "2 MB save must not revoke 99 MB phone URL");
        assert_eq!(phone.len(), 2);
        // A second large 100 MB save evicts the older large URL immediately.
        let (_p_big2, ev) = phone.push("blob:phone-100mb", 100_000_000);
        assert_eq!(ev, vec!["blob:phone-99mb", "blob:phone-2mb"]);
        assert_eq!(phone.take(p_big), None);
    }

    #[test]
    fn reading_counter_ignores_stale_generation_after_logout_clear() {
        let mut counter = ReadingCounter::default();
        let (old_gen, total) = counter.add(3);
        assert_eq!(total, 3);
        assert_eq!(counter.sub(old_gen, 1), Some(2));

        // Logout clears pending files and advances generation; user logs in again and
        // starts reading 2 new files while the old batch is still unwinding.
        counter.clear();
        let (new_gen, total) = counter.add(2);
        assert_ne!(old_gen, new_gen);
        assert_eq!(total, 2);

        // Old batch finishing/dropping must not subtract from the new session's count.
        assert_eq!(counter.sub(old_gen, 2), None);
        assert_eq!(counter.sub(new_gen, 1), Some(1));
        assert_eq!(counter.sub(new_gen, 1), Some(0));
        assert_eq!(counter.sub(new_gen, 1), None);
        assert_eq!(counter.finish_idle(), None);
    }
}
