//! Privacy-safe crash diagnostics and local crash notes (`A7-3`, `A7-4`, `A7-10`, P6).
//!
//! Shared between the terminal binary and the browser shell:
//! - [`BuildInfo::current`] exposes offline-safe build metadata emitted by `engine/build.rs`.
//! - [`place()`] strips home directories, usernames, `/build/source/`, `/nix/store/<hash>-`,
//!   Cargo registry indices, and git checkout prefixes from `Location::file()`.
//! - [`CrashNote`] formats and strictly validates the allowlisted 8-line local crash note
//!   (`<= 512` bytes write cap, `<= 1024` bytes read cap): never panic payloads, message
//!   text, IDs, paths, URLs, or profile names.
//! - On native targets, [`install_panic_hook`] replaces Rust's default hook from the start
//!   of `main()`. Formatting and writing `<log_dir>/last-crash.txt` (`0600`, `O_NOFOLLOW`,
//!   atomic rename) uses pre-computed `CString` paths, stack buffers, and raw POSIX syscalls
//!   with zero `Mutex` locks and zero heap allocation (and runs before `terminal::restore()`
//!   and `tracing::error!`, which may take terminal/subscriber locks). Background-thread
//!   panic locations go into a lock-free slot so a worker supervisor calls
//!   [`record_worker_panic`] only on uncaught `JoinError::is_panic()` (never on
//!   `catch_unwind` such as `matrix::paging` `#5416`).
//!
//! | File | Holds |
//! |---|---|
//! | `note.rs` | the note: what it may say, writing and reading it |
//! | `place.rs` | the place in the source, without what a path gives away |
//! | `crash_loop.rs` | crashes that follow each other quickly, in the browser |
//! | `caught.rs` | panics that are caught, which are no crash |
//! | `native.rs` | the terminal's panic hook, and the note on the disk |
//!
//! In here are the names and limits that all of them, and the browser's page, go by.

mod caught;
mod crash_loop;
#[cfg(not(target_family = "wasm"))]
mod native;
mod note;
mod place;

pub use caught::{catch_unwind_future, catch_unwind_sync};
pub use crash_loop::{is_rapid_crash_loop, is_recent_crash_loop_entry, record_crash_loop};
#[cfg(not(target_family = "wasm"))]
pub use native::{
    install_panic_hook, read_note_file, record_worker_panic, record_worker_panic_for,
    remove_note_file, scope_survivable_task, set_note_path, set_part, supervise_worker_task,
};
#[cfg(all(test, not(target_family = "wasm")))]
pub(crate) use native::{is_survivable_task_for_test, is_worker_slot_suppressed_for_test};
pub use note::{
    BuildInfo, CrashNote, CrashPart, format_note, format_note_with_where, now_utc_secs,
};
pub use place::place;

/// Header line of every local crash note.
pub const NOTE_HEADER: &str = "matrix-rat crash note";
/// Browser `localStorage` key storing the latest sanitized crash note.
pub const STORAGE_KEY: &str = "mr.crash_note";
/// Browser `sessionStorage` key storing recent crash UTC epoch seconds for rapid
/// crash-loop detection (`A1-7`; tiny bounded comma-separated integer timestamps only).
pub const CRASH_LOOP_KEY: &str = "mr.crash_loop";
/// Browser `sessionStorage` flag set by `#overlay-reset-cache` ("Reload & reset message
/// cache") to delete ONLY `{store}::event_cache` before IndexedDB opens (`A1-7`).
pub const RESET_EVENT_CACHE_KEY: &str = "mr.reset_event_cache";
/// Sliding window (seconds) in which [`CRASH_LOOP_THRESHOLD`] crashes trigger an
/// automatic message-cache reset on the next startup.
pub const CRASH_LOOP_WINDOW_SECS: u64 = 60;
/// Number of crashes within [`CRASH_LOOP_WINDOW_SECS`] that trigger a message-cache reset.
pub const CRASH_LOOP_THRESHOLD: usize = 2;
/// Maximum number of timestamps retained in [`CRASH_LOOP_KEY`].
pub const CRASH_LOOP_MAX_ENTRIES: usize = 4;
/// Maximum age (seconds) since the most recent crash for [`CRASH_LOOP_KEY`] to stay active.
pub const CRASH_LOOP_STALE_SECS: u64 = 300;
/// Hard byte cap accepted when reading [`CRASH_LOOP_KEY`] from `sessionStorage`.
pub const CRASH_LOOP_MAX_RAW_BYTES: usize = 128;
/// Maximum byte length emitted when formatting a crash note.
pub const MAX_NOTE_WRITE_BYTES: usize = 512;
/// Maximum byte length accepted when reading a crash note from disk or `localStorage`.
pub const MAX_NOTE_READ_BYTES: usize = 1024;
/// Maximum ASCII length of the `where:` field.
pub const MAX_WHERE_LEN: usize = 120;

/// Honest local-only storage hint shown in the terminal crash-note popup.
pub const TERMINAL_HINT: &str = "Saved locally on this device only — nothing is sent \
    automatically. Sudden OS or out-of-memory kills leave no note.";
/// Honest local-only storage hint shown in the browser crash-note popup and `#overlay`.
pub const BROWSER_HINT: &str = "Saved locally in this browser only — nothing is sent \
    automatically. If the browser or OS closes the tab for memory, no note can be saved.";
/// Honest storage hint shown on `#overlay` when `localStorage.setItem` failed (quota or
/// private browsing), so the user knows to copy the note before closing or reloading.
pub const BROWSER_UNSAVED_HINT: &str = "Not saved locally in this browser — copy it now if \
    you want to keep it. Nothing is sent automatically.";

/// Opt-in developer environment variable (`=1`) that chains Rust's default panic hook
/// after the sanitized handler so `RUST_BACKTRACE` works during local debugging.
///
/// **Default OFF.** Enabling this prints the raw panic message (which may contain message
/// text, IDs, or local paths) directly to stderr — never enable in normal or sensitive runs.
pub const RAW_PANIC_ENV: &str = "MATRIX_RAT_RAW_PANIC";

#[cfg(test)]
mod tests;
