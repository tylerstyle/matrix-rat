//! Crashes of the terminal program: the panic hook, and the note it writes to the disk. In the hook
//! nothing takes a lock and nothing asks for memory: the thread that failed may hold either.

use core::fmt::Write as _;
use std::cell::Cell;
use std::ffi::{CStr, CString};
use std::fs::OpenOptions;
use std::io::Read as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering, fence};

use super::note::{StackBuf, format_location_into, format_note_into};
use super::{
    CrashNote, CrashPart, MAX_NOTE_READ_BYTES, MAX_NOTE_WRITE_BYTES, MAX_WHERE_LEN, RAW_PANIC_ENV,
    now_utc_secs,
};
use crate::paths::Paths;
use crate::platform::Platform;

struct NotePaths {
    path: CString,
    /// Per-PID temp sibling for the fatal panic hook (`last-crash.txt.<pid>.hook.tmp`).
    tmp_hook: CString,
    /// Per-PID temp sibling for `record_worker_panic` (`last-crash.txt.<pid>.worker.tmp`).
    tmp_worker: CString,
}

impl NotePaths {
    pub(super) fn from_file(file: &Path) -> Option<Self> {
        let pid = std::process::id();
        Self::from_file_with_tag(file, &pid.to_string())
    }

    pub(super) fn from_file_with_tag(file: &Path, tag: &str) -> Option<Self> {
        let mut hook_os = file.as_os_str().to_os_string();
        hook_os.push(format!(".{tag}.hook.tmp"));
        let mut worker_os = file.as_os_str().to_os_string();
        worker_os.push(format!(".{tag}.worker.tmp"));
        let path = CString::new(file.as_os_str().as_bytes()).ok()?;
        let tmp_hook = CString::new(hook_os.as_bytes()).ok()?;
        let tmp_worker = CString::new(worker_os.as_bytes()).ok()?;
        Some(Self {
            path,
            tmp_hook,
            tmp_worker,
        })
    }
}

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

/// Lock-free, heap-free single-slot stash for the most recent uncaught background-thread
/// panic location (`place:line` + UTC unix seconds). Zero `Mutex`es so it can never
/// poison or deadlock inside the panic hook, and never writes `last-crash.txt` directly —
/// a worker supervisor calls [`record_worker_panic`] only on uncaught
/// `JoinError::is_panic()`, preventing false notes from `catch_unwind` (`#5416`).
struct WorkerPanicSlot {
    /// `0` = empty; even `> 0` = published snapshot; odd = writer in progress.
    seq: AtomicU64,
    len: AtomicUsize,
    when_secs: AtomicU64,
    has_when: AtomicBool,
    supervised: AtomicBool,
    location: [AtomicU8; MAX_WHERE_LEN],
}

impl WorkerPanicSlot {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            len: AtomicUsize::new(0),
            when_secs: AtomicU64::new(0),
            has_when: AtomicBool::new(false),
            supervised: AtomicBool::new(false),
            location: [const { AtomicU8::new(0) }; MAX_WHERE_LEN],
        }
    }

    fn store(&self, location: &[u8], when_secs: Option<u64>, supervised: bool) {
        let cur = self.seq.load(Ordering::Acquire);
        if cur & 1 != 0 {
            // Another thread is mid-write; never spin inside a panic hook.
            return;
        }
        // Never let an unsupervised background panic clobber an undrained supervised
        // worker panic (or any already-occupied slot from an earlier uncaught panic).
        if cur != 0 && (!supervised || self.supervised.load(Ordering::Acquire)) {
            return;
        }
        let writing = cur.wrapping_add(1);
        if self
            .seq
            .compare_exchange(cur, writing, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let n = location.len().min(MAX_WHERE_LEN);
        for (dst, &byte) in self.location.iter().zip(location.iter()).take(n) {
            dst.store(byte, Ordering::Relaxed);
        }
        self.len.store(n, Ordering::Relaxed);
        self.supervised.store(supervised, Ordering::Relaxed);
        match when_secs {
            Some(secs) => {
                self.when_secs.store(secs, Ordering::Relaxed);
                self.has_when.store(true, Ordering::Relaxed);
            }
            None => {
                self.when_secs.store(0, Ordering::Relaxed);
                self.has_when.store(false, Ordering::Relaxed);
            }
        }
        // Guarantee even non-zero sequence number so `0` remains reserved for "empty".
        let published = writing.wrapping_add(1);
        let published = if published == 0 { 2 } else { published };
        self.seq.store(published, Ordering::Release);
    }

    fn take_into(&self, dst: &mut [u8; MAX_WHERE_LEN]) -> Option<(usize, Option<u64>)> {
        for _ in 0..4 {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 == 0 || (s1 & 1) != 0 {
                return None;
            }
            let n = self.len.load(Ordering::Relaxed).min(MAX_WHERE_LEN);
            for (out, src) in dst.iter_mut().zip(self.location.iter()).take(n) {
                *out = src.load(Ordering::Relaxed);
            }
            let when = self
                .has_when
                .load(Ordering::Relaxed)
                .then(|| self.when_secs.load(Ordering::Relaxed));
            fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Relaxed);
            if s1 == s2
                && self
                    .seq
                    .compare_exchange(s1, 0, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                // Do not write `self.supervised = false` after resetting `seq` to 0:
                // a concurrent supervised `store` could already have claimed `seq == 0`
                // and set `supervised = true`, and every subsequent `store` overwrites
                // `supervised` before publishing (N4).
                return Some((n, when));
            }
        }
        None
    }

    #[cfg(test)]
    fn clear(&self) {
        let mut scratch = [0u8; MAX_WHERE_LEN];
        let _ = self.take_into(&mut scratch);
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.seq.load(Ordering::Acquire) == 0
    }

    #[cfg(test)]
    fn is_supervised(&self) -> bool {
        self.seq.load(Ordering::Acquire) != 0 && self.supervised.load(Ordering::Acquire)
    }
}

static WORKER_PANIC_SLOT: WorkerPanicSlot = WorkerPanicSlot::new();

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

fn write_all_fd(fd: libc::c_int, bytes: &[u8]) -> bool {
    let mut written = 0usize;
    while written < bytes.len() {
        let slice = &bytes[written..];
        // SAFETY: `slice.as_ptr()` is valid for `slice.len()` bytes; `write(2)` only
        // reads from it.
        let n = unsafe { libc::write(fd, slice.as_ptr().cast(), slice.len()) };
        if n > 0 {
            written += n as usize;
        } else if n < 0 && last_errno() == libc::EINTR {
            continue;
        } else {
            return false;
        }
    }
    true
}

fn last_errno() -> libc::c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Writes `bytes` atomically with raw POSIX syscalls:
/// `unlink(tmp)` -> `open(tmp, O_WRONLY|O_CREAT|O_EXCL|O_NOFOLLOW|O_CLOEXEC, 0o600)` ->
/// write loop -> `close` -> `rename(tmp, path)`.
///
/// Never allocates, never panics, never follows symlinks at `tmp` or `path` (`rename`
/// atomically replaces any symlink at `path`), and enforces owner-only `0o600` mode.
pub(super) fn write_note_file_raw(path: &CStr, tmp: &CStr, bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > MAX_NOTE_WRITE_BYTES {
        return false;
    }
    // SAFETY: `tmp` and `path` are valid NUL-terminated C strings.
    unsafe {
        let _ = libc::unlink(tmp.as_ptr());
        let flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let mode: libc::c_uint = 0o600;
        let fd = libc::open(tmp.as_ptr(), flags, mode);
        if fd < 0 {
            return false;
        }
        let wrote = write_all_fd(fd, bytes);
        let closed = libc::close(fd) == 0;
        if !wrote || !closed {
            let _ = libc::unlink(tmp.as_ptr());
            return false;
        }
        if libc::rename(tmp.as_ptr(), path.as_ptr()) != 0 {
            let _ = libc::unlink(tmp.as_ptr());
            return false;
        }
    }
    true
}

/// Reads and validates `<log_dir>/last-crash.txt` on startup or in `doctor`.
/// Strictly read-only, refuses symlinks (`O_NOFOLLOW`), FIFOs (`O_NONBLOCK` + regular
/// file check), and non-regular files, caps read at [`MAX_NOTE_READ_BYTES`], and
/// rejects anything failing [`CrashNote::parse`].
pub fn read_note_file(path: &Path) -> Option<CrashNote> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_NOTE_READ_BYTES as u64 {
        return None;
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_NOTE_READ_BYTES));
    let mut limited = file.take(MAX_NOTE_READ_BYTES as u64 + 1);
    limited.read_to_end(&mut buf).ok()?;
    if buf.len() > MAX_NOTE_READ_BYTES {
        return None;
    }
    let text = std::str::from_utf8(&buf).ok()?;
    CrashNote::parse(text)
}

/// Removes `<log_dir>/last-crash.txt` without following symlinks, and sweeps any
/// orphaned per-PID temp siblings (`last-crash.txt.*.tmp`) that are regular files owned
/// by our effective UID (N6).
/// Returns `Ok(())` if the file was deleted or already absent; returns `Err` if removal
/// failed (e.g. read-only directory) or the path is a directory.
pub fn remove_note_file(path: &Path) -> std::io::Result<()> {
    let res = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Err(std::io::Error::new(
            std::io::ErrorKind::IsADirectory,
            "crash note path is a directory",
        )),
        Ok(_) => std::fs::remove_file(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    };
    if res.is_ok() {
        sweep_stale_tmp_files(path);
    }
    res
}

fn sweep_stale_tmp_files(path: &Path) {
    let (Some(dir), Some(base)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    // SAFETY: `geteuid()` is always safe to call.
    let uid = unsafe { libc::geteuid() };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(rest) = name_str.strip_prefix(base) else {
            continue;
        };
        if !rest.starts_with('.') || !rest.ends_with(".tmp") {
            continue;
        }
        let candidate = entry.path();
        if let Ok(meta) = std::fs::symlink_metadata(&candidate)
            && meta.is_file()
            && !meta.file_type().is_symlink()
            && meta.uid() == uid
        {
            let _ = std::fs::remove_file(&candidate);
        }
    }
}

/// Test helper: writes raw bytes via [`write_note_file_raw`] for unit tests.
#[cfg(test)]
pub(super) fn write_note_file_for_test(path: &Path, bytes: &[u8]) -> bool {
    let Some(paths) = NotePaths::from_file(path) else {
        return false;
    };
    write_note_file_raw(&paths.path, &paths.tmp_hook, bytes)
}

/// Test helper: writes raw bytes with an explicit temp suffix (simulating distinct PIDs).
#[cfg(test)]
pub(super) fn write_note_file_with_tag_for_test(path: &Path, tag: &str, bytes: &[u8]) -> bool {
    let Some(paths) = NotePaths::from_file_with_tag(path, tag) else {
        return false;
    };
    write_note_file_raw(&paths.path, &paths.tmp_hook, bytes)
}

#[cfg(test)]
pub(super) fn note_tmp_names_for_test(path: &Path) -> Option<(String, String)> {
    let paths = NotePaths::from_file(path)?;
    Some((
        paths.tmp_hook.to_str().ok()?.to_owned(),
        paths.tmp_worker.to_str().ok()?.to_owned(),
    ))
}
