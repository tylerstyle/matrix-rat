//! Privacy-safe crash diagnostics and local crash notes (`A7-3`, `A7-4`, `A7-10`, P6).
//!
//! Shared between the terminal binary and the browser shell:
//! - [`BuildInfo::current`] exposes offline-safe build metadata emitted by `engine/build.rs`.
//! - [`place`] strips home directories, usernames, `/build/source/`, `/nix/store/<hash>-`,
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

#[cfg(not(target_family = "wasm"))]
mod native;

use core::fmt::{self, Write as _};

use crate::platform::Platform;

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

/// Compile-time build metadata emitted by `engine/build.rs` (zero paths or hostnames).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildInfo {
    pub version: &'static str,
    pub commit: &'static str,
    pub profile: &'static str,
    pub target: &'static str,
}

impl BuildInfo {
    /// Returns the compile-time build metadata for this binary/module.
    pub const fn current() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            commit: env!("MATRIX_RAT_BUILD_COMMIT"),
            profile: env!("MATRIX_RAT_BUILD_PROFILE"),
            target: env!("MATRIX_RAT_TARGET"),
        }
    }

    /// Formats `<commit> (<profile>)`, e.g. `717c556 (release)`.
    pub fn build_label(&self) -> String {
        format!("{} ({})", self.commit, self.profile)
    }
}

/// Closed enum of components recorded in the `part:` field of a crash note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CrashPart {
    Ui = 0,
    Worker = 1,
    Serve = 2,
    Mcp = 3,
    PushGateway = 4,
    Cli = 5,
    Doctor = 6,
    WebShell = 7,
    WebWorker = 8,
    JsTrap = 9,
}

impl CrashPart {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ui => "ui",
            Self::Worker => "worker",
            Self::Serve => "serve",
            Self::Mcp => "mcp",
            Self::PushGateway => "push-gateway",
            Self::Cli => "cli",
            Self::Doctor => "doctor",
            Self::WebShell => "web-shell",
            Self::WebWorker => "web-worker",
            Self::JsTrap => "js-trap",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ui" => Some(Self::Ui),
            "worker" => Some(Self::Worker),
            "serve" => Some(Self::Serve),
            "mcp" => Some(Self::Mcp),
            "push-gateway" => Some(Self::PushGateway),
            "cli" => Some(Self::Cli),
            "doctor" => Some(Self::Doctor),
            "web-shell" => Some(Self::WebShell),
            "web-worker" => Some(Self::WebWorker),
            "js-trap" => Some(Self::JsTrap),
            _ => None,
        }
    }

    #[cfg(not(target_family = "wasm"))]
    const fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Ui,
            1 => Self::Worker,
            2 => Self::Serve,
            3 => Self::Mcp,
            4 => Self::PushGateway,
            5 => Self::Cli,
            6 => Self::Doctor,
            7 => Self::WebShell,
            8 => Self::WebWorker,
            9 => Self::JsTrap,
            _ => Self::Cli,
        }
    }
}

/// Validated, privacy-safe local crash note.
#[derive(Clone, PartialEq, Eq)]
pub struct CrashNote {
    pub version: String,
    pub build: String,
    pub target: String,
    pub platform: Platform,
    pub part: CrashPart,
    pub location: String,
    pub when: String,
}

/// Hand-written: structural metadata only.
impl fmt::Debug for CrashNote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CrashNote")
            .field("platform", &self.platform)
            .field("part", &self.part)
            .finish_non_exhaustive()
    }
}

impl CrashNote {
    pub const fn platform_str(&self) -> &'static str {
        platform_str(self.platform)
    }

    /// Formats the canonical 8-line UTF-8 crash note (always `<= MAX_NOTE_WRITE_BYTES`).
    pub fn format(&self) -> String {
        let mut buf = StackBuf::<MAX_NOTE_WRITE_BYTES>::new();
        write_note_fields(
            &mut buf,
            &self.version,
            &self.build,
            &self.target,
            self.platform,
            self.part,
            &self.location,
            &self.when,
        );
        buf.as_str().to_owned()
    }

    /// Parses and strictly validates a crash note against the field and charset allowlist.
    /// Returns `None` on oversized input, unknown/missing/duplicate fields, or any disallowed
    /// character or path prefix.
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.len() > MAX_NOTE_READ_BYTES || raw.contains('\0') {
            return None;
        }
        let trimmed = raw.strip_suffix('\n').unwrap_or(raw);
        let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
        let mut lines = trimmed
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l));

        if lines.next()? != NOTE_HEADER {
            return None;
        }

        let mut version: Option<&str> = None;
        let mut build: Option<&str> = None;
        let mut target: Option<&str> = None;
        let mut platform: Option<Platform> = None;
        let mut part: Option<CrashPart> = None;
        let mut location: Option<&str> = None;
        let mut when: Option<&str> = None;

        for line in lines {
            let (key, val) = line.split_once(": ")?;
            match key {
                "version" if version.is_none() && is_valid_version(val) => version = Some(val),
                "build" if build.is_none() && is_valid_build(val) => build = Some(val),
                "target" if target.is_none() && is_valid_target(val) => target = Some(val),
                "platform" if platform.is_none() => {
                    platform = match val {
                        "terminal" => Some(Platform::Terminal),
                        "browser" => Some(Platform::Browser),
                        _ => return None,
                    };
                }
                "part" if part.is_none() => part = Some(CrashPart::parse(val)?),
                "where" if location.is_none() && is_valid_where(val) => location = Some(val),
                "when" if when.is_none() && is_valid_when(val) => when = Some(val),
                _ => return None,
            }
        }

        let note = Self {
            version: version?.to_owned(),
            build: build?.to_owned(),
            target: target?.to_owned(),
            platform: platform?,
            part: part?,
            location: location?.to_owned(),
            when: when?.to_owned(),
        };
        if note.format().len() > MAX_NOTE_WRITE_BYTES {
            return None;
        }
        Some(note)
    }
}

const fn platform_str(platform: Platform) -> &'static str {
    match platform {
        Platform::Terminal => "terminal",
        Platform::Browser => "browser",
    }
}

/// Sanitizes a Rust source path (`Location::file()`) so crash logs and local crash notes
/// never contain home directories, usernames, `/build/source/`, or `/nix/store/<hash>`.
///
/// Shared by both the terminal and browser panic hooks (`A7-4`).
pub fn place(file: &str) -> &str {
    if file.is_empty() {
        return "unknown";
    }
    let candidate = place_raw(file);
    if candidate.is_empty()
        || candidate.starts_with('/')
        || candidate.contains("..")
        || candidate.contains('\\')
    {
        let base = basename(file);
        if base.is_empty() || base.contains("..") {
            "unknown"
        } else {
            base
        }
    } else {
        candidate
    }
}

fn basename(file: &str) -> &str {
    file.rsplit(['/', '\\']).next().unwrap_or(file)
}

fn place_raw(file: &str) -> &str {
    if file.contains('\\') {
        return basename(file);
    }
    // 1. Cargo registry dependencies: `.../registry/src/<index>/<crate>-<ver>/src/...`
    if let Some((_, rest)) = file.split_once("/registry/src/") {
        return rest.split_once('/').map_or(rest, |(_, after)| after);
    }
    // 2. Cargo git checkouts: `.../git/checkouts/<repo>-<hash>/<rev>/...`
    if let Some((_, rest)) = file.split_once("/git/checkouts/") {
        return rest;
    }
    // 3. Rust compiler standard library: `/rustc/<hash>/library/...`
    if let Some(rest) = file.strip_prefix("/rustc/")
        && let Some((_, after)) = rest.split_once('/')
        && after.starts_with("library/")
    {
        return after;
    }
    // 4. Relative workspace paths (`engine/src/...`, `web/src/...`, `src/...`), except
    //    build-script output paths containing `/target/` or `/out/`.
    if !file.starts_with('/') {
        if file.contains("/target/") || file.contains("/out/") {
            return basename(file);
        }
        return file;
    }
    // 5. Workspace crate source roots anywhere under an absolute path (covers local
    //    checkouts, `/build/source/`, and `/nix/store/<hash>-.../` without leaking any
    //    leading directory or derivation hash).
    for marker in ["/engine/src/", "/web/src/"] {
        if let Some(idx) = file.rfind(marker) {
            return &file[idx + 1..];
        }
    }
    // 6. Nix sandbox `/build/source/...` and `/build/...` vendored crates.
    if let Some(rest) = file.strip_prefix("/build/source/") {
        if rest.starts_with("src/") {
            return rest;
        }
        return basename(rest);
    }
    // 7. Nix store `/nix/store/<hash>-<name>/...`: drop `<hash>-` and never leak `<name>`
    //    unless it is a versioned crate directory (`<crate>-<digit>.../src/...`).
    if let Some(rest) = file.strip_prefix("/nix/store/")
        && let Some((_, after_hash)) = rest.split_once('-')
        && let Some((pkg, inner)) = after_hash.split_once('/')
    {
        if inner.starts_with("src/") {
            if is_versioned_crate_dir(pkg) {
                return after_hash;
            }
            return inner;
        }
        if let Some(vendored) = strip_vendor_crate(inner) {
            return vendored;
        }
        return basename(inner);
    }
    if let Some(rest) = file.strip_prefix("/build/")
        && let Some(vendored) = strip_vendor_crate(rest)
    {
        return vendored;
    }
    // 8. Generic `/src/` inside an absolute path: keep `src/<file>` ONLY when the part
    //    after the last `/src/` has no `/` (e.g. `/some/repo/src/main.rs` -> `src/main.rs`),
    //    or when the segment immediately before `/src/` is a versioned crate directory
    //    (`<crate>-<ver>/src/...` without `/target/` or `/out/`). Otherwise fall back to
    //    basename so private repo names like `/home/alice/src/acme-client/lib.rs` or
    //    `/home/alice/src/acme/benches/x.rs` never leak (N2).
    if let Some(idx) = file.rfind("/src/") {
        let after = &file[idx + "/src/".len()..];
        if !after.is_empty() && !after.contains('/') {
            return &file[idx + 1..];
        }
        if !after.contains("/target/") && !after.contains("/out/") {
            let before = &file[..idx];
            if let Some(parent_start) = before.rfind('/') {
                let parent = &before[parent_start + 1..];
                if is_versioned_crate_dir(parent) {
                    return &file[parent_start + 1..];
                }
            }
        }
    }
    // 9. Fallback: basename only (never leaks home dir, username, or /nix/store/<hash>).
    basename(file)
}

/// True for `<crate>-<digit>...` (e.g. `ratatui-0.30.2`, `matrix-sdk-0.20.0`).
fn is_versioned_crate_dir(seg: &str) -> bool {
    let Some((name, ver)) = seg.rsplit_once('-') else {
        return false;
    };
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && ver.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && ver
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// Matches `vendor/<crate>-<ver>/src/...` or `<crate>-<ver>/src/...` inside a Nix vendor dir.
fn strip_vendor_crate(rest: &str) -> Option<&str> {
    let after = rest
        .split_once("/vendor/")
        .map(|(_, r)| r)
        .or_else(|| rest.strip_prefix("vendor/"))
        .unwrap_or(rest);
    let (pkg, inner) = after.split_once('/')?;
    (inner.starts_with("src/") && is_versioned_crate_dir(pkg)).then_some(after)
}

/// Current UTC time as whole seconds since `1970-01-01T00:00:00Z` (zero tzdb / zero alloc).
pub fn now_utc_secs() -> Option<u64> {
    crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// Converts Unix seconds into `(year, month, day, hour, minute, second)` UTC using Howard
/// Hinnant's civil-from-days algorithm (pure integer math, zero allocation, zero tzdb).
fn utc_parts(unix_secs: u64) -> Option<(i32, u8, u8, u8, u8, u8)> {
    const MAX_SECS: u64 = 253_402_300_799; // 9999-12-31T23:59:59Z
    if unix_secs > MAX_SECS {
        return None;
    }
    let secs_of_day = (unix_secs % 86_400) as u32;
    let hour = (secs_of_day / 3600) as u8;
    let minute = ((secs_of_day % 3600) / 60) as u8;
    let second = (secs_of_day % 60) as u8;

    let days = (unix_secs / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + i64::from(m <= 2)) as i32;
    Some((year, m as u8, d as u8, hour, minute, second))
}

fn format_utc_into<const N: usize>(buf: &mut StackBuf<N>, unix_secs: Option<u64>) {
    if let Some((y, mo, d, h, mi, s)) = unix_secs.and_then(utc_parts) {
        let _ = write!(buf, "{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z");
    } else {
        let _ = buf.write_str("unknown");
    }
}

/// Formats a sanitized `place:line` (or `"unknown"`) into a stack buffer of at most
/// [`MAX_WHERE_LEN`] ASCII bytes with zero heap allocations.
fn format_location_into(buf: &mut StackBuf<MAX_WHERE_LEN>, file: Option<&str>, line: Option<u32>) {
    let (Some(file), Some(line)) = (file, line) else {
        let _ = buf.write_str("unknown");
        return;
    };
    let line_digits = decimal_digits(line);
    let max_place = MAX_WHERE_LEN.saturating_sub(1 + line_digits);
    let candidate = place(file);
    let chosen = if is_valid_where_path(candidate) && candidate.len() <= max_place {
        candidate
    } else {
        let base = basename(candidate);
        if is_valid_where_path(base) && base.len() <= max_place {
            base
        } else {
            let _ = buf.write_str("unknown");
            return;
        }
    };
    let _ = write!(buf, "{chosen}:{line}");
}

fn decimal_digits(mut n: u32) -> usize {
    let mut digits = 1usize;
    while n >= 10 {
        n /= 10;
        digits += 1;
    }
    digits
}

/// Formats a complete, allowlisted crash note (suitable for browser `localStorage` or
/// tests) using the same zero-alloc stack formatter as the native panic hook.
pub fn format_note(
    platform: Platform,
    part: CrashPart,
    build_override: Option<&str>,
    target_override: Option<&str>,
    file: Option<&str>,
    line: Option<u32>,
    unix_secs: Option<u64>,
) -> String {
    let mut loc = StackBuf::<MAX_WHERE_LEN>::new();
    format_location_into(&mut loc, file, line);
    format_note_with_where(
        platform,
        part,
        build_override,
        target_override,
        loc.as_str(),
        unix_secs,
    )
}

/// Formats a crash note using an already-sanitized `where:` string (such as a closed JS
/// trap kind or pre-sanitized `place:line`). Falls back to `"unknown"` if disallowed.
pub fn format_note_with_where(
    platform: Platform,
    part: CrashPart,
    build_override: Option<&str>,
    target_override: Option<&str>,
    location: &str,
    unix_secs: Option<u64>,
) -> String {
    let mut buf = StackBuf::<MAX_NOTE_WRITE_BYTES>::new();
    format_note_into(
        &mut buf,
        platform,
        part,
        build_override,
        target_override,
        location,
        unix_secs,
    );
    buf.as_str().to_owned()
}

fn format_note_into(
    out: &mut StackBuf<MAX_NOTE_WRITE_BYTES>,
    platform: Platform,
    part: CrashPart,
    build_override: Option<&str>,
    target_override: Option<&str>,
    location: &str,
    unix_secs: Option<u64>,
) {
    let info = BuildInfo::current();
    let version = if is_valid_version(info.version) {
        info.version
    } else {
        "unknown"
    };

    let mut default_build = StackBuf::<64>::new();
    let _ = write!(default_build, "{} ({})", info.commit, info.profile);
    let build = build_override
        .map(str::trim)
        .filter(|b| is_valid_build(b))
        .unwrap_or_else(|| {
            if is_valid_build(default_build.as_str()) {
                default_build.as_str()
            } else {
                "unknown"
            }
        });

    let target = target_override
        .map(str::trim)
        .filter(|t| is_valid_target(t))
        .unwrap_or_else(|| {
            if is_valid_target(info.target) {
                info.target
            } else {
                "unknown"
            }
        });

    let safe_where = if is_valid_where(location) {
        location
    } else {
        "unknown"
    };

    let mut when = StackBuf::<32>::new();
    format_utc_into(&mut when, unix_secs);

    write_note_fields(
        out,
        version,
        build,
        target,
        platform,
        part,
        safe_where,
        when.as_str(),
    );
}

#[allow(clippy::too_many_arguments)]
fn write_note_fields(
    out: &mut StackBuf<MAX_NOTE_WRITE_BYTES>,
    version: &str,
    build: &str,
    target: &str,
    platform: Platform,
    part: CrashPart,
    location: &str,
    when: &str,
) {
    let _ = writeln!(out, "{NOTE_HEADER}");
    let _ = writeln!(out, "version: {version}");
    let _ = writeln!(out, "build: {build}");
    let _ = writeln!(out, "target: {target}");
    let _ = writeln!(out, "platform: {}", platform_str(platform));
    let _ = writeln!(out, "part: {}", part.as_str());
    let _ = writeln!(out, "where: {location}");
    let _ = writeln!(out, "when: {when}");
}

// --- Allowlist validators ---------------------------------------------------------------

fn is_valid_version(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
}

fn is_valid_build(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'_' | b'-' | b'(' | b')' | b' ')
        })
}

fn is_valid_target(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn is_valid_where_path(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_WHERE_LEN
        && !s.starts_with('/')
        && !s.contains("..")
        && !s.contains("//")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'+' | b'-'))
}

fn is_valid_where(s: &str) -> bool {
    if s.is_empty() || s.len() > MAX_WHERE_LEN {
        return false;
    }
    if let Some((path, line)) = s.split_once(':') {
        // At most one `:`, followed strictly by 1..=10 ASCII digits (blocks URLs & Matrix IDs).
        is_valid_where_path(path)
            && (1..=10).contains(&line.len())
            && line.bytes().all(|b| b.is_ascii_digit())
    } else {
        is_valid_where_path(s)
    }
}

fn is_valid_when(s: &str) -> bool {
    if s == "unknown" {
        return true;
    }
    let b = s.as_bytes();
    if b.len() != 20 {
        return false;
    }
    let digits = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    if !digits.iter().all(|&i| b[i].is_ascii_digit()) {
        return false;
    }
    if b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return false;
    }
    let two = |i: usize| (b[i] - b'0') * 10 + (b[i + 1] - b'0');
    let month = two(5);
    let day = two(8);
    let hour = two(11);
    let minute = two(14);
    let second = two(17);
    (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour <= 23
        && minute <= 59
        && second <= 60
}

// --- Rapid crash-loop tracking (`A1-7`) -------------------------------------------------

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

// --- Zero-alloc stack buffer ------------------------------------------------------------

struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackBuf<N> {
    const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    fn as_str(&self) -> &str {
        // Only valid UTF-8 `&str` slices are ever written through `fmt::Write`.
        core::str::from_utf8(self.as_bytes()).unwrap_or("")
    }
}

impl<const N: usize> fmt::Write for StackBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let avail = N.saturating_sub(self.len);
        if avail == 0 {
            return Ok(());
        }
        let bytes = s.as_bytes();
        let take = if bytes.len() <= avail {
            bytes.len()
        } else {
            // Never split a UTF-8 codepoint if ever truncated.
            let mut end = avail;
            while end > 0 && !s.is_char_boundary(end) {
                end -= 1;
            }
            end
        };
        self.buf[self.len..self.len + take].copy_from_slice(&bytes[..take]);
        self.len += take;
        Ok(())
    }
}

// --- Caught-panic future wrapper (native suppresses worker panic slot writes) -----------

#[cfg(not(target_family = "wasm"))]
struct SuppressWorkerSlot;

#[cfg(not(target_family = "wasm"))]
impl SuppressWorkerSlot {
    fn enter() -> Self {
        native::enter_caught_unwind();
        Self
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for SuppressWorkerSlot {
    fn drop(&mut self) {
        native::leave_caught_unwind();
    }
}

#[cfg(target_family = "wasm")]
struct SuppressWorkerSlot;

#[cfg(target_family = "wasm")]
impl SuppressWorkerSlot {
    fn enter() -> Self {
        Self
    }
}

struct CatchUnwindFuture<F> {
    inner: F,
}

impl<F: core::future::Future> core::future::Future for CatchUnwindFuture<F> {
    type Output = Result<F::Output, Box<dyn core::any::Any + Send>>;

    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Self::Output> {
        // SAFETY: structural pin projection to `self.inner`: `CatchUnwindFuture` never
        // moves `inner` out of `self`, has no custom `Drop` that moves `inner`, and only
        // auto-implements `Unpin` when `F: Unpin` (matching `pin-project` invariants).
        let inner = unsafe { self.map_unchecked_mut(|s| &mut s.inner) };
        let _suppress = SuppressWorkerSlot::enter();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(core::task::Poll::Pending) => core::task::Poll::Pending,
            Ok(core::task::Poll::Ready(out)) => core::task::Poll::Ready(Ok(out)),
            Err(payload) => core::task::Poll::Ready(Err(payload)),
        }
    }
}

/// Runs `fut` inside `catch_unwind` while suppressing writes to the native worker panic
/// slot during each poll, so caught SDK panics (such as matrix-sdk `#5416`) can never
/// clobber an uncaught worker panic's location.
pub fn catch_unwind_future<F: core::future::Future>(
    fut: F,
) -> impl core::future::Future<Output = Result<F::Output, Box<dyn core::any::Any + Send>>> {
    CatchUnwindFuture { inner: fut }
}

/// Synchronous companion to [`catch_unwind_future`]: catches panics in `f` without letting
/// them touch the native worker panic slot.
pub fn catch_unwind_sync<R>(f: impl FnOnce() -> R) -> Result<R, Box<dyn core::any::Any + Send>> {
    let _suppress = SuppressWorkerSlot::enter();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
}

// --- Native panic hook, lock-free worker slot, and POSIX note persistence ---------------

#[cfg(not(target_family = "wasm"))]
pub use native::{
    install_panic_hook, read_note_file, record_worker_panic, record_worker_panic_for,
    remove_note_file, scope_survivable_task, set_note_path, set_part, supervise_worker_task,
};
#[cfg(all(test, not(target_family = "wasm")))]
pub(crate) use native::{is_survivable_task_for_test, is_worker_slot_suppressed_for_test};

#[cfg(test)]
mod tests;
