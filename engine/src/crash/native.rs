//! Crashes of the terminal program: the panic hook, and the note that is left on the disk. The hook
//! puts the note together and writes it without a lock and without asking for memory, for the
//! thread that failed may hold either. The terminal and the log come after that.
//!
//! `note_file.rs` has the note on the disk, `worker_slot.rs` the place where a thread in the
//! background failed.

mod note_file;
mod worker_slot;

use core::fmt::Write as _;
use std::cell::Cell;
#[cfg(test)]
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

use note_file::{NotePaths, write_all_fd, write_note_file_raw};
use worker_slot::WORKER_PANIC_SLOT;

use super::note::{StackBuf, format_location_into, format_note_into};
use super::{CrashPart, MAX_NOTE_WRITE_BYTES, MAX_WHERE_LEN, RAW_PANIC_ENV, now_utc_secs};
use crate::paths::Paths;
use crate::platform::Platform;

#[cfg(test)]
pub(super) use note_file::{
    note_tmp_names_for_test, write_note_file_for_test, write_note_file_with_tag_for_test,
};
pub use note_file::{read_note_file, remove_note_file};

static INSTALLED: AtomicBool = AtomicBool::new(false);
static ACTIVE_PART: AtomicU8 = AtomicU8::new(CrashPart::Cli as u8);
static NOTE_PATHS: OnceLock<NotePaths> = OnceLock::new();
/// Zero-TLS fallback identifying the interface/main pthread when TLS has already been
/// torn down during thread exit.
static INTERFACE_PTHREAD: AtomicUsize = AtomicUsize::new(0);
/// First fatal process-ending panic wins: prevents nested destructor panics during
/// unwinding from overwriting `last-crash.txt` or printing duplicate stderr banners.
static FATAL_PANIC_RECORDED: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
static RESTORE_OVERRIDE: OnceLock<fn()> = OnceLock::new();

fn call_restore() {
    #[cfg(test)]
    if let Some(override_fn) = RESTORE_OVERRIDE.get() {
        override_fn();
        return;
    }
    crate::shell::terminal::restore();
}

tokio::task_local! {
    /// Task-local marker set by [`supervise_worker_task`] on supervised worker tasks so
    /// their uncaught panic locations cannot be overwritten by unrelated background
    /// threads before the supervisor drains [`WORKER_PANIC_SLOT`].
    static SUPERVISED_WORKER: ();
    /// Task-local marker set by [`scope_survivable_task`] on spawned tasks whose panics
    /// are caught by a `JoinSet` on a `current_thread` runtime (e.g. MCP tool calls or
    /// `serve` connections) so a survived task panic never writes `last-crash.txt`,
    /// never prints `"stopped unexpectedly"`, and never latches `FATAL_PANIC_RECORDED`.
    static SURVIVABLE_TASK: ();
}

/// Runs a worker task inside the supervised-worker task-local scope so an uncaught
/// panic inside it takes priority in [`WORKER_PANIC_SLOT`] until the supervisor calls
/// [`record_worker_panic`].
pub async fn supervise_worker_task<F: core::future::Future>(fut: F) -> F::Output {
    SUPERVISED_WORKER.scope((), fut).await
}

/// Runs a spawned task inside the survivable-task scope so a panic caught by its
/// `JoinSet` logs a sanitized background warning without writing `last-crash.txt` or
/// latching `FATAL_PANIC_RECORDED` (even when polled on the main `current_thread`).
pub async fn scope_survivable_task<F: core::future::Future>(fut: F) -> F::Output {
    SURVIVABLE_TASK.scope((), fut).await
}

fn in_supervised_worker() -> bool {
    SUPERVISED_WORKER.try_with(|()| true).unwrap_or(false)
}

fn in_survivable_task() -> bool {
    SURVIVABLE_TASK.try_with(|()| true).unwrap_or(false)
}

thread_local! {
    /// Marks the thread that installed the panic hook (main/interface thread), read via
    /// `try_with` so panics during TLS teardown never abort on `std::thread::current()`.
    static IS_INTERFACE_THREAD: Cell<bool> = const { Cell::new(false) };
    /// Prevents re-entrant hook execution / double-panic aborts.
    static IN_HOOK: Cell<bool> = const { Cell::new(false) };
    /// Nesting depth of `catch_unwind_future` / `catch_unwind_sync` on this thread;
    /// while `> 0`, panics do not touch [`WORKER_PANIC_SLOT`].
    static SUPPRESS_WORKER_SLOT_DEPTH: Cell<u32> = const { Cell::new(0) };
}

pub(super) fn enter_caught_unwind() {
    let _ = SUPPRESS_WORKER_SLOT_DEPTH.try_with(|d| d.set(d.get().saturating_add(1)));
}

pub(super) fn leave_caught_unwind() {
    let _ = SUPPRESS_WORKER_SLOT_DEPTH.try_with(|d| d.set(d.get().saturating_sub(1)));
}

fn slot_suppressed() -> bool {
    SUPPRESS_WORKER_SLOT_DEPTH
        .try_with(|d| d.get() > 0)
        .unwrap_or(false)
}

struct ResetInHook;
impl Drop for ResetInHook {
    fn drop(&mut self) {
        let _ = IN_HOOK.try_with(|flag| flag.set(false));
    }
}

fn current_pthread() -> usize {
    // SAFETY: `pthread_self()` is always safe, async-signal-safe, and TLS-independent.
    unsafe { libc::pthread_self() as usize }
}

fn is_on_interface_thread() -> bool {
    match IS_INTERFACE_THREAD.try_with(Cell::get) {
        Ok(flag) => flag,
        Err(_) => {
            let main_pt = INTERFACE_PTHREAD.load(Ordering::Acquire);
            main_pt != 0 && main_pt == current_pthread()
        }
    }
}

/// What the unified panic hook does for `(part, on_interface)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HookAction {
    /// Interactive TUI main thread panicked: write `last-crash.txt` first (before
    /// stdout/mutex locks), restore terminal, print one sanitized stderr line, log
    /// validated `place:line`. First panic wins on nested unwinding panics.
    UiFatal,
    /// Background thread in interactive UI panicked: log validated `place:line` and
    /// stash in `WORKER_PANIC_SLOT` (unless inside `catch_unwind`). Zero stdout/stderr,
    /// zero `restore()`, zero note file yet (protects `$EDITOR` / `Ctrl-Z`, `A7-2`).
    UiBackground,
    /// Background thread in `serve` or `mcp` panicked: stash in `WORKER_PANIC_SLOT`
    /// (unless inside `catch_unwind`), print one sanitized stderr line (never stdout,
    /// keeping MCP JSON-RPC clean), log validated `place:line`.
    DaemonBackground,
    /// Request handler thread in `push-gateway` panicked while the HTTP server keeps
    /// serving: print one sanitized stderr line with survived-handler wording, log
    /// validated `place:line`, write no file.
    PushGatewayHandler,
    /// Main thread of `serve` / `mcp` / `cli` / `doctor` / `push-gateway`, or any
    /// thread of CLI/doctor: write `last-crash.txt` first (if a note path was
    /// configured), restore terminal if `on_interface`, print one sanitized stderr
    /// line, log validated `place:line`. First panic wins.
    ProcessFatal,
}

pub(super) const fn hook_action(part: CrashPart, on_interface: bool) -> HookAction {
    match (part, on_interface) {
        (CrashPart::Ui, true) => HookAction::UiFatal,
        (CrashPart::Ui, false) => HookAction::UiBackground,
        (CrashPart::Serve | CrashPart::Mcp, false) => HookAction::DaemonBackground,
        (CrashPart::PushGateway, false) => HookAction::PushGatewayHandler,
        (
            CrashPart::Serve
            | CrashPart::Mcp
            | CrashPart::PushGateway
            | CrashPart::Cli
            | CrashPart::Doctor,
            true,
        )
        | (
            CrashPart::Worker
            | CrashPart::Cli
            | CrashPart::Doctor
            | CrashPart::WebShell
            | CrashPart::WebWorker
            | CrashPart::JsTrap,
            _,
        ) => HookAction::ProcessFatal,
    }
}

/// Installs the unified, privacy-safe panic hook once, recording the calling thread as
/// the main/interface thread. Safe to call again — subsequent calls are no-ops and do
/// **not** overwrite the active [`CrashPart`] (use [`set_part`] for explicit mode
/// transitions after CLI parsing).
///
/// When [`RAW_PANIC_ENV`] (`MATRIX_RAT_RAW_PANIC=1`) is set at install time (default
/// OFF), Rust's default hook is chained after the sanitized handler so developers can
/// inspect `RUST_BACKTRACE`. **This prints raw panic messages** and must never be
/// enabled in normal or sensitive runs.
pub fn install_panic_hook(initial_part: CrashPart) {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    ACTIVE_PART.store(initial_part as u8, Ordering::Release);
    let _ = IS_INTERFACE_THREAD.try_with(|flag| flag.set(true));
    INTERFACE_PTHREAD.store(current_pthread(), Ordering::Release);

    let chain_raw = std::env::var_os(RAW_PANIC_ENV).is_some_and(|v| v == "1");
    let previous = chain_raw.then(std::panic::take_hook);

    std::panic::set_hook(Box::new(move |info| {
        let _reset = match IN_HOOK.try_with(|flag| flag.replace(true)) {
            Ok(true) => return,
            Ok(false) => Some(ResetInHook),
            Err(_) => None,
        };

        let file = info.location().map(std::panic::Location::file);
        let line = info.location().map(std::panic::Location::line);
        let when = now_utc_secs();
        let mut loc = StackBuf::<MAX_WHERE_LEN>::new();
        format_location_into(&mut loc, file, line);

        // Panics inside `catch_unwind_future` / `catch_unwind_sync` are caught and
        // handled by the caller (e.g. matrix-sdk `#5416`): log sanitized location only,
        // never touch `WORKER_PANIC_SLOT`, `restore()`, `last-crash.txt`, or the
        // fatal-panic latch (N1).
        if slot_suppressed() {
            log_panic(loc.as_str());
            return;
        }

        // Spawned tasks caught by a `JoinSet` (e.g. MCP tool calls on a
        // `current_thread` runtime) survive without ending the process: emit a
        // sanitized background warning without writing `last-crash.txt` or latching
        // `FATAL_PANIC_RECORDED` (N1).
        if in_survivable_task() {
            write_stderr_background(loc.as_str());
            log_panic(loc.as_str());
            if let Some(prev) = previous.as_ref() {
                prev(info);
            }
            return;
        }

        let part = CrashPart::from_u8(ACTIVE_PART.load(Ordering::Acquire));
        let on_interface = is_on_interface_thread();

        match hook_action(part, on_interface) {
            HookAction::UiFatal => {
                if !FATAL_PANIC_RECORDED.swap(true, Ordering::AcqRel) {
                    // Write crash note BEFORE `restore()` so a stalled SSH stdout or a
                    // panic inside `restore()` cannot lose the note.
                    let saved = write_global_note(part, loc.as_str(), when, true);
                    call_restore();
                    write_stderr_fatal(loc.as_str(), saved);
                    log_panic(loc.as_str());
                    if let Some(prev) = previous.as_ref() {
                        prev(info);
                    }
                } else {
                    call_restore();
                }
            }
            HookAction::UiBackground => {
                WORKER_PANIC_SLOT.store(loc.as_bytes(), when, in_supervised_worker());
                log_panic(loc.as_str());
            }
            HookAction::DaemonBackground => {
                WORKER_PANIC_SLOT.store(loc.as_bytes(), when, in_supervised_worker());
                write_stderr_background(loc.as_str());
                log_panic(loc.as_str());
                if let Some(prev) = previous.as_ref() {
                    prev(info);
                }
            }
            HookAction::PushGatewayHandler => {
                write_stderr_push_gateway_handler(loc.as_str());
                log_panic(loc.as_str());
                if let Some(prev) = previous.as_ref() {
                    prev(info);
                }
            }
            HookAction::ProcessFatal => {
                if !FATAL_PANIC_RECORDED.swap(true, Ordering::AcqRel) {
                    let saved = write_global_note(part, loc.as_str(), when, true);
                    if on_interface {
                        // Idempotent no-op unless e.g. `doctor` entered raw mode.
                        call_restore();
                    }
                    write_stderr_fatal(loc.as_str(), saved);
                    log_panic(loc.as_str());
                    if let Some(prev) = previous.as_ref() {
                        prev(info);
                    }
                } else if on_interface {
                    call_restore();
                }
            }
        }
    }));
}

/// Updates the component name recorded in the panic hook once CLI args are parsed.
pub fn set_part(part: CrashPart) {
    ACTIVE_PART.store(part as u8, Ordering::Release);
}

#[cfg(test)]
pub(super) fn active_part() -> CrashPart {
    CrashPart::from_u8(ACTIVE_PART.load(Ordering::Acquire))
}

/// Pre-computes the `<log_dir>/last-crash.txt` and per-PID `.tmp` `CString`s into a
/// `OnceLock` so the panic hook writes the note with zero heap allocation and zero
/// `Mutex` locks. Never creates directories (caller creates them for `ui`/`serve`;
/// `push-gateway`, `doctor`, and `--demo` intentionally skip calling this).
pub fn set_note_path(paths: &Paths) {
    if let Some(note_paths) = NotePaths::from_file(&paths.crash_note_file()) {
        let _ = NOTE_PATHS.set(note_paths);
    }
}

/// Persists the last background-thread panic location to `last-crash.txt` as
/// `part: worker`. Called by a worker supervisor ONLY when `JoinError::is_panic()` is
/// observed (never on `catch_unwind` such as `matrix::paging` `#5416`).
pub fn record_worker_panic() -> bool {
    record_worker_panic_for(CrashPart::Worker)
}

/// Like [`record_worker_panic`], allowing callers to tag the exact component.
pub fn record_worker_panic_for(part: CrashPart) -> bool {
    let mut raw_loc = [0u8; MAX_WHERE_LEN];
    let (loc_str, when) = match WORKER_PANIC_SLOT.take_into(&mut raw_loc) {
        Some((n, when)) => {
            let s = core::str::from_utf8(&raw_loc[..n]).unwrap_or("unknown");
            (s, when.or_else(now_utc_secs))
        }
        None => ("unknown", now_utc_secs()),
    };
    write_global_note(part, loc_str, when, false)
}

/// Test helper: drains `WORKER_PANIC_SLOT` and writes into an explicit file path.
#[cfg(test)]
pub(super) fn record_worker_panic_to(file: &Path, part: CrashPart) -> bool {
    let Some(paths) = NotePaths::from_file(file) else {
        return false;
    };
    let mut raw_loc = [0u8; MAX_WHERE_LEN];
    let (loc_str, when) = match WORKER_PANIC_SLOT.take_into(&mut raw_loc) {
        Some((n, when)) => {
            let s = core::str::from_utf8(&raw_loc[..n]).unwrap_or("unknown");
            (s, when.or_else(now_utc_secs))
        }
        None => ("unknown", now_utc_secs()),
    };
    let mut buf = StackBuf::<MAX_NOTE_WRITE_BYTES>::new();
    format_note_into(
        &mut buf,
        Platform::Terminal,
        part,
        None,
        None,
        loc_str,
        when,
    );
    write_note_file_raw(&paths.path, &paths.tmp_worker, buf.as_bytes())
}

#[cfg(test)]
pub(super) fn stash_worker_panic_for_test(
    file: Option<&str>,
    line: Option<u32>,
    when: Option<u64>,
    supervised: bool,
) {
    if slot_suppressed() {
        return;
    }
    let mut loc = StackBuf::<MAX_WHERE_LEN>::new();
    format_location_into(&mut loc, file, line);
    WORKER_PANIC_SLOT.store(loc.as_bytes(), when, supervised);
}

#[cfg(test)]
pub(super) fn clear_worker_slot_for_test() {
    WORKER_PANIC_SLOT.clear();
}

#[cfg(test)]
pub(super) fn worker_slot_is_empty_for_test() -> bool {
    WORKER_PANIC_SLOT.is_empty()
}

#[cfg(test)]
pub(super) fn worker_slot_is_supervised_for_test() -> bool {
    WORKER_PANIC_SLOT.is_supervised()
}

#[cfg(test)]
pub fn is_worker_slot_suppressed_for_test() -> bool {
    slot_suppressed()
}

#[cfg(test)]
pub fn is_survivable_task_for_test() -> bool {
    in_survivable_task()
}

#[cfg(test)]
pub(super) fn set_restore_override_for_test(f: fn()) {
    let _ = RESTORE_OVERRIDE.set(f);
}

/// Splits a pre-validated `place:line` (or `"unknown"`) for structured logging so an
/// unvalidated path string is never passed to `tracing::error!`.
pub(super) fn split_validated_location(location: &str) -> Option<(&str, u32)> {
    let (file, line_str) = location.rsplit_once(':')?;
    let line: u32 = line_str.parse().ok()?;
    (!file.is_empty()).then_some((file, line))
}

fn log_panic(location: &str) {
    match split_validated_location(location) {
        Some((file, line)) => tracing::error!(file, line, "panic"),
        None => tracing::error!(location, "panic"),
    }
}

fn write_global_note(part: CrashPart, location: &str, when: Option<u64>, is_hook: bool) -> bool {
    let Some(paths) = NOTE_PATHS.get() else {
        return false;
    };
    let mut buf = StackBuf::<MAX_NOTE_WRITE_BYTES>::new();
    format_note_into(
        &mut buf,
        Platform::Terminal,
        part,
        None,
        None,
        location,
        when,
    );
    let tmp = if is_hook {
        &paths.tmp_hook
    } else {
        &paths.tmp_worker
    };
    write_note_file_raw(&paths.path, tmp, buf.as_bytes())
}

fn write_stderr_fatal(location: &str, saved: bool) {
    let mut line = StackBuf::<256>::new();
    let _ = writeln!(line, "matrix-rat stopped unexpectedly ({location})");
    if saved {
        let _ = writeln!(
            line,
            "A local crash note was saved; run `matrix-rat doctor` to view it."
        );
    }
    write_all_fd(libc::STDERR_FILENO, line.as_bytes());
}

fn write_stderr_background(location: &str) {
    let mut line = StackBuf::<256>::new();
    let _ = writeln!(line, "matrix-rat background task panicked ({location})");
    write_all_fd(libc::STDERR_FILENO, line.as_bytes());
}

fn write_stderr_push_gateway_handler(location: &str) {
    let mut line = StackBuf::<256>::new();
    let _ = writeln!(
        line,
        "matrix-rat push-gateway handler panicked ({location})"
    );
    write_all_fd(libc::STDERR_FILENO, line.as_bytes());
}

#[cfg(test)]
mod tests;
