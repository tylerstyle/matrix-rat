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
mod native {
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

    use super::{
        CrashNote, CrashPart, MAX_NOTE_READ_BYTES, MAX_NOTE_WRITE_BYTES, MAX_WHERE_LEN,
        RAW_PANIC_ENV, StackBuf, format_location_into, format_note_into, now_utc_secs,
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

    fn write_global_note(
        part: CrashPart,
        location: &str,
        when: Option<u64>,
        is_hook: bool,
    ) -> bool {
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
        let (Some(dir), Some(base)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
        else {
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
}

#[cfg(not(target_family = "wasm"))]
pub use native::{
    install_panic_hook, read_note_file, record_worker_panic, record_worker_panic_for,
    remove_note_file, scope_survivable_task, set_note_path, set_part, supervise_worker_task,
};
#[cfg(all(test, not(target_family = "wasm")))]
pub(crate) use native::{is_survivable_task_for_test, is_worker_slot_suppressed_for_test};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_info_current_produces_valid_ascii_fields_without_git() {
        let info = BuildInfo::current();
        assert!(
            is_valid_version(info.version),
            "version: {:?}",
            info.version
        );
        assert!(
            info.commit == "unknown" || {
                let hex = info.commit.strip_suffix("+dirty").unwrap_or(info.commit);
                (7..=40).contains(&hex.len())
                    && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            },
            "commit: {:?}",
            info.commit
        );
        assert!(
            !info.profile.is_empty() && info.profile.is_ascii(),
            "profile: {:?}",
            info.profile
        );
        assert!(is_valid_target(info.target), "target: {:?}", info.target);
        let label = info.build_label();
        assert!(is_valid_build(&label), "build label: {label:?}");
        for forbidden in ["/home/", "/Users/", "/root/", "/nix/store/", "@"] {
            assert!(!label.contains(forbidden), "{forbidden} in {label}");
            assert!(!info.target.contains(forbidden), "{forbidden} in target");
        }
    }

    #[test]
    fn place_strips_registry_git_checkouts_build_source_nix_store_and_home_paths() {
        assert_eq!(place("src/app.rs"), "src/app.rs");
        assert_eq!(place("engine/src/app.rs"), "engine/src/app.rs");
        assert_eq!(place("web/src/page.rs"), "web/src/page.rs");
        assert_eq!(
            place(
                "/home/alice/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ratatui-0.30.2/src/buffer.rs"
            ),
            "ratatui-0.30.2/src/buffer.rs"
        );
        assert_eq!(
            place(
                "/home/someone/.cargo/git/checkouts/ratzilla-7e2b124d88432e8b/2f6f7ef/src/backend/dom.rs"
            ),
            "ratzilla-7e2b124d88432e8b/2f6f7ef/src/backend/dom.rs"
        );
        assert_eq!(
            place("/build/source/engine/src/matrix/mod.rs"),
            "engine/src/matrix/mod.rs"
        );
        assert_eq!(place("/build/source/web/src/start.rs"), "web/src/start.rs");
        assert_eq!(place("/build/source/src/main.rs"), "src/main.rs");
        assert_eq!(
            place("/nix/store/0123456789abcdef-matrix-rat/engine/src/app.rs"),
            "engine/src/app.rs"
        );
        assert_eq!(
            place("/nix/store/012345-matrix-rat-1.7.0/web/src/shell.rs"),
            "web/src/shell.rs"
        );
        assert_eq!(place("/nix/store/012345-source/src/main.rs"), "src/main.rs");
        assert_eq!(
            place("/nix/store/012345-ratatui-0.30.2/src/buffer.rs"),
            "ratatui-0.30.2/src/buffer.rs"
        );
        assert_eq!(
            place("/nix/store/012345-vendor/matrix-sdk-0.20.0/src/client.rs"),
            "matrix-sdk-0.20.0/src/client.rs"
        );
        assert_eq!(
            place("/nix/store/012345-alice-secret/private/foo.rs"),
            "foo.rs"
        );
        assert_eq!(place("/home/alice/elsewhere/lib.rs"), "lib.rs");
        assert_eq!(place("/home/alice/secret/foo.rs"), "foo.rs");
        assert_eq!(
            place("/rustc/1234567890abcdef/library/core/src/panicking.rs"),
            "library/core/src/panicking.rs"
        );
        assert_eq!(place("../home/alice/secret.rs"), "secret.rs");
        assert_eq!(place(r"C:\Users\alice\secret\foo.rs"), "foo.rs");
        // Finding #15 & N2: build-script output paths and absolute paths with a higher
        // `/src/` (e.g. `~/src/<private-repo>/...`) must fall back to basename so private
        // repo names never leak, while `<crate>-<ver>/src/...` and `.../src/<file>` stay.
        assert_eq!(
            place("/home/alice/src/acme-client/target/release/build/x-1/out/gen.rs"),
            "gen.rs"
        );
        assert_eq!(
            place("/home/alice/src/acme-client/out/bindings.rs"),
            "bindings.rs"
        );
        assert_eq!(place("/home/alice/src/acme-client/lib.rs"), "lib.rs");
        assert_eq!(place("/home/alice/src/acme/benches/x.rs"), "x.rs");
        assert_eq!(place("/home/alice/my-repo/src/main.rs"), "src/main.rs");
        assert_eq!(
            place("/home/alice/vendor/ratatui-0.30.2/src/widgets/block.rs"),
            "ratatui-0.30.2/src/widgets/block.rs"
        );
        assert_eq!(place("target/debug/build/foo/out/gen.rs"), "gen.rs");
        assert_eq!(place(""), "unknown");
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn build_git_watches_head_reflog_and_packed_refs_for_normal_and_worktree_checkouts() {
        mod build_git {
            include!("../build_git.rs");
        }

        let base = std::env::temp_dir().join(format!("mr-build-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        // 1. No `.git` (Nix build): empty watch list.
        let nix_src = base.join("nix-src");
        std::fs::create_dir_all(&nix_src).unwrap();
        assert!(build_git::watch_git_paths(&nix_src).is_empty());

        // 2. Normal checkout whose active branch ref is packed (no loose refs/heads/main).
        let normal = base.join("normal");
        let dot_git = normal.join(".git");
        std::fs::create_dir_all(dot_git.join("logs")).unwrap();
        std::fs::write(dot_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            dot_git.join("logs").join("HEAD"),
            "0000000 1111111 commit\n",
        )
        .unwrap();
        std::fs::write(
            dot_git.join("packed-refs"),
            "1111111111111111111111111111111111111111 refs/heads/main\n",
        )
        .unwrap();
        let watched = build_git::watch_git_paths(&normal);
        assert!(watched.contains(&dot_git.join("HEAD")), "{watched:?}");
        assert!(
            watched.contains(&dot_git.join("logs").join("HEAD")),
            "must watch logs/HEAD for packed refs: {watched:?}"
        );
        assert!(
            watched.contains(&dot_git.join("packed-refs")),
            "must watch packed-refs in normal checkouts: {watched:?}"
        );

        // 3. Linked git worktree with `commondir`.
        let wt = base.join("worktree");
        let wt_git = dot_git.join("worktrees").join("wt1");
        std::fs::create_dir_all(wt_git.join("logs")).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        std::fs::write(wt_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        std::fs::write(wt_git.join("logs").join("HEAD"), "0000000 1111111 commit\n").unwrap();
        let wt_watched = build_git::watch_git_paths(&wt);
        assert!(wt_watched.contains(&wt_git.join("HEAD")), "{wt_watched:?}");
        assert!(
            wt_watched.contains(&wt_git.join("logs").join("HEAD")),
            "{wt_watched:?}"
        );
        assert!(
            wt_watched
                .iter()
                .any(|p| p.ends_with("packed-refs") && p.is_file()),
            "{wt_watched:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn utc_civil_date_math_matches_jiff_across_epoch_leaps_and_centuries() {
        let cases: &[(u64, &str)] = &[
            (0, "1970-01-01T00:00:00Z"),
            (951_868_799, "2000-02-29T23:59:59Z"),
            (1_700_000_000, "2023-11-14T22:13:20Z"),
            (1_709_210_096, "2024-02-29T12:34:56Z"),
            (1_797_430_925, "2026-12-16T14:22:05Z"),
            (4_107_542_400, "2100-03-01T00:00:00Z"),
        ];
        for &(secs, expected) in cases {
            let mut buf = StackBuf::<32>::new();
            format_utc_into(&mut buf, Some(secs));
            assert_eq!(buf.as_str(), expected, "secs={secs}");
            let jiff_ts = jiff::Timestamp::from_second(secs as i64).unwrap();
            assert_eq!(jiff_ts.to_string(), expected);
        }
        let mut unknown = StackBuf::<32>::new();
        format_utc_into(&mut unknown, None);
        assert_eq!(unknown.as_str(), "unknown");
    }

    #[test]
    fn crash_note_roundtrip_enforces_schema_caps_and_strict_allowlist() {
        let text = format_note(
            Platform::Terminal,
            CrashPart::Ui,
            Some("717c556 (release)"),
            Some("x86_64-unknown-linux-gnu"),
            Some("/nix/store/deadbeef-matrix-rat/engine/src/ui/timeline.rs"),
            Some(412),
            Some(1_797_430_925),
        );
        assert!(text.len() <= MAX_NOTE_WRITE_BYTES, "len={}", text.len());
        let note = CrashNote::parse(&text).expect("valid note parses");
        assert_eq!(note.build, "717c556 (release)");
        assert_eq!(note.target, "x86_64-unknown-linux-gnu");
        assert_eq!(note.platform, Platform::Terminal);
        assert_eq!(note.part, CrashPart::Ui);
        assert_eq!(note.location, "engine/src/ui/timeline.rs:412");
        assert_eq!(note.when, "2026-12-16T14:22:05Z");
        assert_eq!(note.format(), text);

        // Browser JS trap kind without `:line` is also valid.
        let trap = format_note_with_where(
            Platform::Browser,
            CrashPart::JsTrap,
            Some("1.7.0+717c556"),
            Some("wasm32-unknown-unknown"),
            "wasm-oom-or-trap",
            Some(1_797_430_925),
        );
        let parsed = CrashNote::parse(&trap).expect("js trap note parses");
        assert_eq!(parsed.platform, Platform::Browser);
        assert_eq!(parsed.part, CrashPart::JsTrap);
        assert_eq!(parsed.location, "wasm-oom-or-trap");

        // Debug output never echoes location or build fields.
        let dbg = format!("{note:?}");
        assert!(!dbg.contains("timeline.rs"), "{dbg}");

        // Reject unknown fields, tampered paths, Matrix IDs, URLs, panic messages, oversize.
        let bad_cases = [
            // Extra field (e.g. raw panic message)
            format!("{text}message: secret body\n"),
            // Leading slash path in where
            text.replace("engine/src/ui/timeline.rs:412", "/home/alice/secret.rs:1"),
            // Matrix ID in where
            text.replace("engine/src/ui/timeline.rs:412", "@alice:example.org"),
            // URL in where
            text.replace("engine/src/ui/timeline.rs:412", "https://evil.example/a"),
            // Path traversal in where
            text.replace("engine/src/ui/timeline.rs:412", "../etc/passwd:1"),
            // Unknown part
            text.replace("part: ui", "part: custom-secret"),
            // Bad platform
            text.replace("platform: terminal", "platform: desktop"),
            // Bad timestamp
            text.replace("2026-12-16T14:22:05Z", "2026-99-99T99:99:99Z"),
            // Missing header
            text.replacen(NOTE_HEADER, "other header", 1),
            // Oversized > 1024 bytes
            format!("{text}{}", " ".repeat(MAX_NOTE_READ_BYTES)),
        ];
        for bad in bad_cases {
            assert_eq!(CrashNote::parse(&bad), None, "must reject: {bad:?}");
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn hook_action_keeps_background_ui_panics_silent_and_covers_all_modes() {
        use native::{HookAction, hook_action};
        assert_eq!(hook_action(CrashPart::Ui, true), HookAction::UiFatal);
        // A7-2: background panic in UI (including during `$EDITOR` / `Ctrl-Z` when
        // released) is ALWAYS UiBackground: zero restore, zero stdout/stderr.
        assert_eq!(hook_action(CrashPart::Ui, false), HookAction::UiBackground);
        assert_eq!(
            hook_action(CrashPart::Serve, true),
            HookAction::ProcessFatal
        );
        assert_eq!(
            hook_action(CrashPart::Serve, false),
            HookAction::DaemonBackground
        );
        assert_eq!(hook_action(CrashPart::Mcp, true), HookAction::ProcessFatal);
        assert_eq!(
            hook_action(CrashPart::Mcp, false),
            HookAction::DaemonBackground
        );
        assert_eq!(hook_action(CrashPart::Cli, true), HookAction::ProcessFatal);
        assert_eq!(
            hook_action(CrashPart::Doctor, true),
            HookAction::ProcessFatal
        );
        // PushGateway main thread is fatal; worker handler panics survive with dedicated wording.
        assert_eq!(
            hook_action(CrashPart::PushGateway, true),
            HookAction::ProcessFatal
        );
        assert_eq!(
            hook_action(CrashPart::PushGateway, false),
            HookAction::PushGatewayHandler
        );

        // `split_validated_location` only extracts sanitized `place:line` pairs for logging.
        assert_eq!(
            native::split_validated_location("engine/src/app.rs:42"),
            Some(("engine/src/app.rs", 42))
        );
        assert_eq!(native::split_validated_location("unknown"), None);
        assert_eq!(native::split_validated_location("not-a-line:abc"), None);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn native_note_file_enforces_0600_refuses_symlinks_fifos_oversize_and_reports_remove_errors() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "mr-crash-file-{}-{}",
            std::process::id(),
            now_utc_secs().unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let file = dir.join("last-crash.txt");
        let target = dir.join("target-secret.txt");
        std::fs::write(&target, "DO NOT TOUCH").unwrap();

        // Finding #8: temp siblings include PID and separate hook vs worker writers.
        let (tmp_hook, tmp_worker) = native::note_tmp_names_for_test(&file).unwrap();
        let pid_str = std::process::id().to_string();
        assert!(tmp_hook.contains(&pid_str), "{tmp_hook}");
        assert!(tmp_worker.contains(&pid_str), "{tmp_worker}");
        assert_ne!(tmp_hook, tmp_worker);

        // Pre-plant symlinks at both `last-crash.txt` and the hook temp path.
        std::os::unix::fs::symlink(&target, &file).unwrap();
        std::os::unix::fs::symlink(&target, &tmp_hook).unwrap();
        // Reading a symlink must return None.
        assert!(read_note_file(&file).is_none());

        // Atomic write unlinks `.tmp` symlink and replaces `last-crash.txt` symlink without
        // modifying `target-secret.txt`, with mode `0600`.
        let text = format_note(
            Platform::Terminal,
            CrashPart::Ui,
            Some("717c556 (debug)"),
            Some("x86_64-unknown-linux-gnu"),
            Some("engine/src/app.rs"),
            Some(99),
            Some(1_797_430_925),
        );
        assert!(native::write_note_file_for_test(&file, text.as_bytes()));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "DO NOT TOUCH");
        let meta = std::fs::symlink_metadata(&file).unwrap();
        assert!(meta.is_file() && !meta.file_type().is_symlink());
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        let parsed = read_note_file(&file).expect("valid written note reads back");
        assert_eq!(parsed.location, "engine/src/app.rs:99");

        // Oversized file is refused on read.
        std::fs::write(&file, format!("{text}{}", "x".repeat(MAX_NOTE_READ_BYTES))).unwrap();
        assert!(read_note_file(&file).is_none());

        // Remove cleans up the note, is idempotent on missing files, and sweeps stale
        // per-PID regular `.tmp` files while leaving symlinks and symlink targets untouched (N6).
        let stale_tmp = dir.join("last-crash.txt.99999.hook.tmp");
        let symlink_tmp = dir.join("last-crash.txt.88888.hook.tmp");
        std::fs::write(&stale_tmp, "orphaned").unwrap();
        std::os::unix::fs::symlink(&target, &symlink_tmp).unwrap();
        remove_note_file(&file).expect("remove existing file");
        assert!(!file.exists());
        assert!(!stale_tmp.exists(), "stale regular .tmp must be swept");
        assert!(
            std::fs::symlink_metadata(&symlink_tmp).is_ok(),
            "symlink .tmp must not be followed or unlinked by sweep"
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "DO NOT TOUCH");
        let _ = std::fs::remove_file(&symlink_tmp);
        remove_note_file(&file).expect("remove already-missing file is Ok");

        // Finding #7: FIFO at `last-crash.txt` must return `None` immediately (`O_NONBLOCK`),
        // never blocking startup or `doctor`.
        let fifo = dir.join("fifo-crash.txt");
        let fifo_c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `fifo_c` is a valid NUL-terminated path in our temp dir.
        let rc = unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed");
        assert!(
            read_note_file(&fifo).is_none(),
            "FIFO must be rejected non-blockingly"
        );
        let _ = std::fs::remove_file(&fifo);

        // Finding #6: `remove_note_file` returns `Err` when deletion fails (directory path
        // and read-only parent directory for non-root).
        let subdir = dir.join("is-a-dir");
        std::fs::create_dir_all(&subdir).unwrap();
        assert!(remove_note_file(&subdir).is_err());

        // SAFETY: `geteuid()` is always safe to call.
        if unsafe { libc::geteuid() } != 0 {
            let ro_dir = dir.join("ro");
            std::fs::create_dir_all(&ro_dir).unwrap();
            let ro_file = ro_dir.join("last-crash.txt");
            assert!(native::write_note_file_for_test(&ro_file, text.as_bytes()));
            std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
            assert!(
                remove_note_file(&ro_file).is_err(),
                "failed delete in read-only directory must return Err"
            );
            std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }

        // Finding #8 & #23: concurrent writers with distinct per-process temp tags never
        // corrupt the target file and leave zero temp files behind.
        let conc_dir = dir.join("concurrent");
        std::fs::create_dir_all(&conc_dir).unwrap();
        let conc_file = conc_dir.join("last-crash.txt");
        let mut threads = Vec::new();
        for tid in 0u32..8 {
            let p = conc_file.clone();
            threads.push(std::thread::spawn(move || {
                let note = format_note(
                    Platform::Terminal,
                    CrashPart::Mcp,
                    Some("717c556 (debug)"),
                    Some("x86_64-unknown-linux-gnu"),
                    Some("engine/src/app.rs"),
                    Some(100 + tid),
                    Some(1_797_430_925 + u64::from(tid)),
                );
                for iter in 0u32..25 {
                    let tag = format!("pid{tid}-{iter}");
                    assert!(native::write_note_file_with_tag_for_test(
                        &p,
                        &tag,
                        note.as_bytes()
                    ));
                }
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        let final_note = read_note_file(&conc_file).expect("final concurrent note must be valid");
        assert!(final_note.location.starts_with("engine/src/app.rs:10"));
        let leftover_tmps: Vec<_> = std::fs::read_dir(&conc_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftover_tmps.is_empty(),
            "leftover temp files: {leftover_tmps:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn worker_panic_slot_protects_supervised_uncaught_panic_from_caught_and_unsupervised_panics() {
        let dir = std::env::temp_dir().join(format!("mr-crash-slot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("last-crash.txt");

        native::clear_worker_slot_for_test();

        // 1. Caught panic via `catch_unwind_sync` suppresses slot writes completely.
        let caught = catch_unwind_sync(|| {
            native::stash_worker_panic_for_test(
                Some("/nix/store/abc-matrix-rat/engine/src/matrix/paging.rs"),
                Some(162),
                Some(1_797_430_925),
                false,
            );
            panic!("simulated #5416");
        });
        assert!(caught.is_err());
        assert!(
            native::worker_slot_is_empty_for_test(),
            "caught unwind must leave WORKER_PANIC_SLOT empty"
        );

        // 2. Unsupervised background panic followed by supervised worker panic: the
        //    supervised panic overwrites the unsupervised one (N3), and subsequent caught
        //    or unsupervised panics CANNOT overwrite the supervised slot.
        native::stash_worker_panic_for_test(
            Some("/build/source/engine/src/portal.rs"),
            Some(55),
            Some(1_797_430_929),
            false,
        );
        assert!(!native::worker_slot_is_empty_for_test());
        assert!(!native::worker_slot_is_supervised_for_test());
        native::stash_worker_panic_for_test(
            Some("/build/source/engine/src/matrix/mod.rs"),
            Some(2500),
            Some(1_797_430_930),
            true,
        );
        assert!(native::worker_slot_is_supervised_for_test());
        let caught_after = catch_unwind_sync(|| {
            native::stash_worker_panic_for_test(
                Some("/nix/store/abc-matrix-rat/engine/src/matrix/paging.rs"),
                Some(162),
                Some(1_797_430_931),
                true,
            );
        });
        assert!(caught_after.is_ok());
        // Unsupervised background thread panic also cannot clobber the supervised slot.
        native::stash_worker_panic_for_test(
            Some("/build/source/engine/src/portal.rs"),
            Some(77),
            Some(1_797_430_932),
            false,
        );

        assert!(native::record_worker_panic_to(&file, CrashPart::Worker));
        let note = read_note_file(&file).expect("worker crash note written");
        assert_eq!(note.part, CrashPart::Worker);
        assert_eq!(note.location, "engine/src/matrix/mod.rs:2500");
        assert_eq!(note.when, "2026-12-16T14:22:10Z");
        assert!(native::worker_slot_is_empty_for_test());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_family = "wasm"))]
    #[inline(never)]
    fn child_trigger_first_panic(canary: &str) -> ! {
        panic!("{canary}");
    }

    #[cfg(not(target_family = "wasm"))]
    #[inline(never)]
    fn child_trigger_caught_paging_panic(canary: &str) -> ! {
        panic!("{canary}");
    }

    #[cfg(not(target_family = "wasm"))]
    #[inline(never)]
    fn child_trigger_uncaught_worker_panic(canary: &str) -> ! {
        panic!("{canary}");
    }

    #[cfg(not(target_family = "wasm"))]
    #[inline(never)]
    fn child_trigger_unsupervised_bg_panic(canary: &str) -> ! {
        panic!("{canary}");
    }

    /// Subprocess helper invoked by `panic_hook_redacts_payloads_across_all_modes`.
    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn child_panic_helper() {
        let Ok(mode) = std::env::var("MR_CRASH_CHILD_MODE") else {
            return;
        };
        let dir = std::path::PathBuf::from(
            std::env::var("MR_CRASH_CHILD_DIR").expect("MR_CRASH_CHILD_DIR"),
        );
        let paths = crate::paths::Paths {
            config_dir: dir.join("config"),
            data_dir: dir.join("data"),
            log_dir: dir.join("log"),
            runtime_dir: dir.join("run"),
            profile: "test".to_owned(),
        };
        let canary = "CANARY_SECRET_BODY @alice:secret.org /home/alice/private.key";

        match mode.as_str() {
            "ui" => {
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Ui);
                set_note_path(&paths);
                let _guard = crate::logging::init(&paths).unwrap();
                panic!("{canary}");
            }
            "serve" => {
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Serve);
                set_note_path(&paths);
                let _guard = crate::logging::init(&paths).unwrap();
                panic!("{canary}");
            }
            "mcp" => {
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Mcp);
                set_note_path(&paths);
                panic!("{canary}");
            }
            "mcp-bg" => {
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Mcp);
                set_note_path(&paths);
                let handle = std::thread::spawn(move || {
                    panic!("{canary}");
                });
                let _ = handle.join();
            }
            "doctor-reinstall" => {
                // Finding #11: second `install_panic_hook(Ui)` (as `TerminalGuard::enter`
                // does during `doctor`) must NOT overwrite `CrashPart::Doctor`.
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Doctor);
                install_panic_hook(CrashPart::Ui);
                assert_eq!(native::active_part(), CrashPart::Doctor);
                set_note_path(&paths);
                panic!("{canary}");
            }
            "nested-drop" => {
                // Finding #3: a second panic inside a `Drop` destructor during unwinding
                // (and Rust's subsequent cleanup abort) must NOT overwrite the first panic's
                // crash note or emit duplicate stderr lines.
                struct PanickingDrop(&'static str);
                impl Drop for PanickingDrop {
                    fn drop(&mut self) {
                        panic!("secondary drop panic {}", self.0);
                    }
                }
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Ui);
                set_note_path(&paths);
                let _guard = PanickingDrop(canary);
                child_trigger_first_panic(canary);
            }
            "restore-aborts" => {
                // Finding #9: discriminating test proving `last-crash.txt` is written
                // BEFORE `restore()` runs. If `restore()` aborts/exits immediately (exit 77),
                // the note file must already be durably renamed on disk.
                fn abort_in_restore() {
                    // SAFETY: `_exit` terminates immediately without further writes.
                    unsafe { libc::_exit(77) };
                }
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Ui);
                set_note_path(&paths);
                native::set_restore_override_for_test(abort_in_restore);
                child_trigger_first_panic(canary);
            }
            "mcp-survivable-then-fatal" => {
                // Terminal N1: on `mcp`'s `current_thread` runtime, a panic inside a
                // spawned `JoinSet` task wrapped in `scope_survivable_task` (or a caught
                // `catch_unwind_sync`) runs on the interface thread, MUST NOT write
                // `last-crash.txt` or latch `FATAL_PANIC_RECORDED`, so a subsequent real
                // fatal panic still writes its own location to `last-crash.txt`.
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Mcp);
                set_note_path(&paths);
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async {
                    let mut calls: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
                    calls.spawn(scope_survivable_task(async move {
                        child_trigger_caught_paging_panic(canary);
                    }));
                    let joined = calls.join_next().await.expect("task completed");
                    assert!(joined.unwrap_err().is_panic());
                    assert!(
                        !paths.crash_note_file().exists(),
                        "survived MCP JoinSet task must not write last-crash.txt"
                    );
                    let caught = catch_unwind_sync(|| {
                        child_trigger_caught_paging_panic(canary);
                    });
                    assert!(caught.is_err());
                    assert!(
                        !paths.crash_note_file().exists(),
                        "caught main-thread unwind must not write last-crash.txt"
                    );
                });
                // Now trigger the real fatal panic on the main thread.
                child_trigger_first_panic(canary);
            }
            "tls-teardown" => {
                // Finding #12: trigger a panic inside a `pthread_key_create` destructor
                // deferred to pass 2 of `PTHREAD_DESTRUCTOR_ITERATIONS`, after std's TLS
                // guard key has completed `std::rt::thread_cleanup()` -> `drop_current()`
                // in pass 1 (regardless of pthread key index order). Under the old hook,
                // `std::thread::current()` panicked inside the hook ("panicked while
                // processing panic") and wrote no note; our hook uses `try_with` +
                // `pthread_self()` fallback and writes the sanitized note cleanly.
                static TLS_MARKER: std::sync::OnceLock<std::path::PathBuf> =
                    std::sync::OnceLock::new();
                static PTHREAD_KEY: std::sync::OnceLock<libc::pthread_key_t> =
                    std::sync::OnceLock::new();
                static PASS_1: u8 = 1;
                static PASS_2: u8 = 2;
                struct DummyTlsDrop;
                impl Drop for DummyTlsDrop {
                    fn drop(&mut self) {}
                }
                thread_local! {
                    static PRIME_STD_TLS_GUARD: std::cell::RefCell<Option<DummyTlsDrop>> =
                        const { std::cell::RefCell::new(None) };
                }
                extern "C" fn after_std_tls_dtor(val: *mut libc::c_void) {
                    if std::ptr::eq(val.cast::<u8>(), &raw const PASS_1) {
                        // Pass 1: re-arm for pass 2 so std's `DTORS` guard key is
                        // guaranteed to have run `drop_current()` before we panic.
                        if let Some(&key) = PTHREAD_KEY.get() {
                            // SAFETY: `key` was created by `pthread_key_create` and `PASS_2`
                            // is a valid non-null static sentinel.
                            unsafe {
                                libc::pthread_setspecific(
                                    key,
                                    (&raw const PASS_2).cast_mut().cast::<libc::c_void>(),
                                );
                            }
                        }
                        return;
                    }
                    if let Some(marker) = TLS_MARKER.get() {
                        let drop_tls_gone = PRIME_STD_TLS_GUARD.try_with(|_| ()).is_err();
                        let std_current_gone = catch_unwind_sync(|| {
                            let _ = std::thread::current();
                        })
                        .is_err();
                        let line = format!(
                            "drop_tls_gone={},std_current_gone={}",
                            u8::from(drop_tls_gone),
                            u8::from(std_current_gone),
                        );
                        let _ = std::fs::write(marker, line);
                    }
                    panic!("CANARY_SECRET_BODY pthread_key dtor");
                }
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                let _ = TLS_MARKER.set(dir.join("tls-marker.txt"));
                install_panic_hook(CrashPart::Cli);
                set_note_path(&paths);
                let handle = std::thread::spawn(|| {
                    let _ = std::thread::current();
                    PRIME_STD_TLS_GUARD.with(|s| *s.borrow_mut() = Some(DummyTlsDrop));
                    let mut key: libc::pthread_key_t = 0;
                    // SAFETY: valid pointer to `key` and C-ABI destructor fn.
                    let rc =
                        unsafe { libc::pthread_key_create(&mut key, Some(after_std_tls_dtor)) };
                    assert_eq!(rc, 0, "pthread_key_create failed");
                    let _ = PTHREAD_KEY.set(key);
                    // SAFETY: non-null static sentinel causes glibc to invoke pass 1 on exit.
                    let rc = unsafe {
                        libc::pthread_setspecific(
                            key,
                            (&raw const PASS_1).cast_mut().cast::<libc::c_void>(),
                        )
                    };
                    assert_eq!(rc, 0, "pthread_setspecific failed");
                });
                let _ = handle.join();
            }
            "raw-panic-optin" => {
                // Finding #13: opt-in `MATRIX_RAT_RAW_PANIC=1` chains the default hook.
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Cli);
                set_note_path(&paths);
                child_trigger_first_panic(canary);
            }
            "push-gateway" => {
                install_panic_hook(CrashPart::PushGateway);
                let _ = crate::logging::init_stderr();
                // Panic on a background worker thread (like an axum request handler).
                let handle = std::thread::spawn(move || {
                    panic!("{canary}");
                });
                let _ = handle.join();
            }
            "ui-bg-editor" => {
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Ui);
                set_note_path(&paths);
                let _guard = crate::logging::init(&paths).unwrap();
                // Terminal is released (e.g. `$EDITOR` or `Ctrl-Z`): background panic must
                // write ZERO bytes to stdout/stderr and write NO crash note on its own.
                let handle = std::thread::spawn(move || {
                    let _ = catch_unwind_sync(|| {
                        child_trigger_caught_paging_panic(canary);
                    });
                });
                handle.join().unwrap();
            }
            "worker-supervisor" => {
                // Finding #14 & #23: distinguish caught `#5416` location vs uncaught worker
                // location by exact line number, including a caught panic occurring *after*
                // the uncaught worker panic before `record_worker_panic()` runs.
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Ui);
                set_note_path(&paths);
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async {
                    // 1. Caught `#5416` panic via `catch_unwind_future` -> no note, empty slot.
                    let caught = rt.spawn(async move {
                        let res = catch_unwind_future(async move {
                            child_trigger_caught_paging_panic(canary);
                        })
                        .await;
                        assert!(res.is_err());
                    });
                    caught.await.unwrap();
                    assert!(!paths.crash_note_file().exists());
                    assert!(native::worker_slot_is_empty_for_test());

                    // 2. Finding #14 / N3: an UNSUPERVISED background thread panics FIRST
                    //    (un-drained), setting `supervised = false`. Then a SUPERVISED worker
                    //    task panics inside `supervise_worker_task`, which MUST overwrite the
                    //    unsupervised slot and mark `supervised = true`!
                    let early_bg = std::thread::spawn(move || {
                        child_trigger_unsupervised_bg_panic(canary);
                    });
                    assert!(early_bg.join().is_err());
                    assert!(!native::worker_slot_is_empty_for_test());
                    assert!(!native::worker_slot_is_supervised_for_test());

                    let uncaught = rt.spawn(supervise_worker_task(async move {
                        child_trigger_uncaught_worker_panic(canary);
                    }));
                    let join_err = uncaught.await.unwrap_err();
                    assert!(join_err.is_panic());
                    assert!(
                        native::worker_slot_is_supervised_for_test(),
                        "supervise_worker_task must publish with supervised = true"
                    );

                    // 3. Another caught `#5416` panic *after* the uncaught worker panic,
                    //    before the supervisor calls `record_worker_panic()`: must NOT
                    //    clobber the uncaught worker panic's exact line!
                    let caught_after = rt.spawn(async move {
                        let res = catch_unwind_future(async move {
                            child_trigger_caught_paging_panic(canary);
                        })
                        .await;
                        assert!(res.is_err());
                    });
                    caught_after.await.unwrap();

                    // 4. Unsupervised background thread panic after supervised worker panic:
                    //    must NOT clobber the supervised worker panic either!
                    let other_bg = std::thread::spawn(move || {
                        child_trigger_unsupervised_bg_panic(canary);
                    });
                    assert!(other_bg.join().is_err());

                    assert!(record_worker_panic());
                });
            }
            other => panic!("unknown mode: {other}"),
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn panic_hook_redacts_payloads_across_all_modes() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let exe = std::env::current_exe().expect("test binary path");
        let run_child_env = |mode: &str, dir: &std::path::Path, extra_env: &[(&str, &str)]| {
            let mut cmd = Command::new(&exe);
            cmd.args(["--exact", "crash::tests::child_panic_helper", "--nocapture"])
                .env("MR_CRASH_CHILD_MODE", mode)
                .env("MR_CRASH_CHILD_DIR", dir)
                .env_remove(RAW_PANIC_ENV);
            for (k, v) in extra_env {
                cmd.env(k, v);
            }
            cmd.output().expect("spawn child test")
        };
        let run_child = |mode: &str, dir: &std::path::Path| run_child_env(mode, dir, &[]);

        let forbidden = [
            "CANARY_SECRET_BODY",
            "@alice",
            "secret.org",
            "/home/alice",
            "private.key",
        ];

        // 1. UI, Serve, MCP, Doctor (after second install_panic_hook(Ui)):
        //    sanitized stderr, sanitized log, 0600 last-crash.txt, zero canary.
        for (mode, expected_part) in [
            ("ui", CrashPart::Ui),
            ("serve", CrashPart::Serve),
            ("mcp", CrashPart::Mcp),
            ("doctor-reinstall", CrashPart::Doctor),
        ] {
            let dir =
                std::env::temp_dir().join(format!("mr-crash-child-{mode}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = run_child(mode, &dir);
            assert!(
                !out.status.success(),
                "{mode} should exit non-zero on panic"
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("engine/src/crash.rs:"),
                "{mode} stderr missing sanitized place: {stderr}"
            );
            for secret in forbidden {
                assert!(
                    !stderr.contains(secret),
                    "{mode} stderr leaked {secret}: {stderr}"
                );
            }
            if mode == "mcp" {
                let stdout = String::from_utf8_lossy(&out.stdout);
                for secret in forbidden {
                    assert!(!stdout.contains(secret), "mcp stdout leaked {secret}");
                }
            }
            let note_path = dir.join("log").join("last-crash.txt");
            let meta = std::fs::symlink_metadata(&note_path)
                .unwrap_or_else(|e| panic!("{mode} missing last-crash.txt: {e}"));
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
            let raw_note = std::fs::read_to_string(&note_path).unwrap();
            for secret in forbidden {
                assert!(!raw_note.contains(secret), "{mode} note leaked {secret}");
            }
            let parsed = read_note_file(&note_path).expect("valid crash note");
            assert_eq!(parsed.part, expected_part);
            assert!(
                parsed.location.starts_with("engine/src/crash.rs:"),
                "{mode} location: {}",
                parsed.location
            );
            for entry in std::fs::read_dir(dir.join("log")).unwrap().flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("matrix-rat.log")
                {
                    let log = std::fs::read_to_string(entry.path()).unwrap();
                    for secret in forbidden {
                        assert!(!log.contains(secret), "{mode} log leaked {secret}: {log}");
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 2. Finding #3: Nested panic inside Drop during unwinding — FIRST panic wins
        //    (both in `last-crash.txt` and single stderr banner).
        {
            let dir =
                std::env::temp_dir().join(format!("mr-crash-child-nested-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = run_child("nested-drop", &dir);
            assert!(!out.status.success());
            let expected_line = line_of_fn_panic_in_source(
                include_str!("crash.rs"),
                "fn child_trigger_first_panic",
            );
            let expected_loc = format!("engine/src/crash.rs:{expected_line}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(
                stderr.matches("matrix-rat stopped unexpectedly").count(),
                1,
                "nested panic must emit only ONE banner: {stderr}"
            );
            assert!(
                stderr.contains(&expected_loc),
                "stderr must report first panic ({expected_loc}): {stderr}"
            );
            for secret in forbidden {
                assert!(!stderr.contains(secret), "nested stderr leaked {secret}");
            }
            let parsed =
                read_note_file(&dir.join("log").join("last-crash.txt")).expect("nested crash note");
            assert_eq!(
                parsed.location, expected_loc,
                "first panic must win in last-crash.txt"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 3. Finding #12: Panic inside a post-std `pthread_key_create` destructor (after
        //    `drop_current()` has torn down Rust TLS) does not double-panic on
        //    `std::thread::current()`, writes sanitized crash note with zero canary.
        {
            let dir =
                std::env::temp_dir().join(format!("mr-crash-child-tls-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = run_child("tls-teardown", &dir);
            assert!(!out.status.success(), "pthread_key dtor aborts after hook");
            let marker = std::fs::read_to_string(dir.join("tls-marker.txt"))
                .expect("pthread_key destructor ran");
            assert_eq!(
                marker, "drop_tls_gone=1,std_current_gone=1",
                "destructor must execute AFTER Rust Drop-TLS and std::thread::current() are torn down"
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("engine/src/crash.rs:"),
                "tls teardown stderr missing sanitized place: {stderr}"
            );
            assert!(
                !stderr.contains("panicked while processing panic"),
                "hook must not double-panic after TLS teardown: {stderr}"
            );
            for secret in forbidden {
                assert!(!stderr.contains(secret), "tls stderr leaked {secret}");
            }
            let parsed =
                read_note_file(&dir.join("log").join("last-crash.txt")).expect("tls crash note");
            assert_eq!(parsed.part, CrashPart::Cli);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 3b. Finding #9: discriminating test — if `restore()` aborts immediately (exit 77),
        //     `last-crash.txt` MUST already be durably written before `restore()` ran.
        {
            let dir =
                std::env::temp_dir().join(format!("mr-crash-child-restore-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = run_child("restore-aborts", &dir);
            assert_eq!(
                out.status.code(),
                Some(77),
                "expected _exit(77) inside restore override: {out:?}"
            );
            let parsed = read_note_file(&dir.join("log").join("last-crash.txt"))
                .expect("last-crash.txt must already exist before restore() runs");
            let first_line = line_of_fn_panic_in_source(
                include_str!("crash.rs"),
                "fn child_trigger_first_panic",
            );
            assert_eq!(parsed.part, CrashPart::Ui);
            assert_eq!(parsed.location, format!("engine/src/crash.rs:{first_line}"));
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 3c. Terminal N1: survived MCP JoinSet task panic + caught main-thread unwind do NOT
        //     write `last-crash.txt` or latch `FATAL_PANIC_RECORDED`; a subsequent real fatal
        //     panic writes its own exact line.
        {
            let dir =
                std::env::temp_dir().join(format!("mr-crash-child-mcpn1-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = run_child("mcp-survivable-then-fatal", &dir);
            assert!(!out.status.success());
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("matrix-rat background task panicked"),
                "survived MCP task must print background warning: {stderr}"
            );
            assert_eq!(
                stderr.matches("matrix-rat stopped unexpectedly").count(),
                1,
                "only the real fatal panic prints stopped unexpectedly: {stderr}"
            );
            for secret in forbidden {
                assert!(!stderr.contains(secret), "mcp-n1 stderr leaked {secret}");
            }
            let parsed = read_note_file(&dir.join("log").join("last-crash.txt"))
                .expect("fatal panic after survived task must write last-crash.txt");
            let fatal_line = line_of_fn_panic_in_source(
                include_str!("crash.rs"),
                "fn child_trigger_first_panic",
            );
            assert_eq!(parsed.part, CrashPart::Mcp);
            assert_eq!(
                parsed.location,
                format!("engine/src/crash.rs:{fatal_line}"),
                "last-crash.txt must hold the SECOND (fatal) location, not the survived task's"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 4. Finding #13: MCP background thread panic prints sanitized stderr line, zero stdout
        //    leak, zero canary.
        {
            let dir =
                std::env::temp_dir().join(format!("mr-crash-child-mcpbg-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = run_child("mcp-bg", &dir);
            assert!(out.status.success());
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("matrix-rat background task panicked (engine/src/crash.rs:"),
                "mcp background panic missing sanitized stderr line: {stderr}"
            );
            for secret in forbidden {
                assert!(!stderr.contains(secret), "mcp-bg stderr leaked {secret}");
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            for secret in forbidden {
                assert!(!stdout.contains(secret), "mcp-bg stdout leaked {secret}");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 5. Finding #13: PushGateway survived handler panic uses survived-handler wording
        //    (never "stopped unexpectedly"), zero canary, NO crash file.
        {
            let dir =
                std::env::temp_dir().join(format!("mr-crash-child-pg-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = run_child("push-gateway", &dir);
            assert!(out.status.success(), "push-gateway helper caught join");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("matrix-rat push-gateway handler panicked (engine/src/crash.rs:"),
                "push-gateway stderr missing handler wording: {stderr}"
            );
            assert!(
                !stderr.contains("stopped unexpectedly"),
                "survived handler panic must not claim server stopped: {stderr}"
            );
            for secret in forbidden {
                assert!(
                    !stderr.contains(secret),
                    "push-gateway stderr leaked {secret}: {stderr}"
                );
            }
            assert!(
                !dir.join("log").exists(),
                "push-gateway must write no files"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 6. Finding #13: Opt-in `MATRIX_RAT_RAW_PANIC=1` chains Rust's default hook (for
        //    developer debugging / RUST_BACKTRACE), whereas default OFF redacts it.
        {
            let dir =
                std::env::temp_dir().join(format!("mr-crash-child-raw-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = run_child_env("raw-panic-optin", &dir, &[(RAW_PANIC_ENV, "1")]);
            assert!(!out.status.success());
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("matrix-rat stopped unexpectedly (engine/src/crash.rs:"),
                "{stderr}"
            );
            assert!(
                stderr.contains("CANARY_SECRET_BODY"),
                "MATRIX_RAT_RAW_PANIC=1 should chain default hook: {stderr}"
            );
            // The local crash note itself MUST STILL remain strictly redacted!
            let raw_note = std::fs::read_to_string(dir.join("log").join("last-crash.txt")).unwrap();
            for secret in forbidden {
                assert!(
                    !raw_note.contains(secret),
                    "crash note must stay redacted even under MATRIX_RAT_RAW_PANIC=1"
                );
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 7. Background panic while `$EDITOR` is active (A7-2): zero stderr, zero note file.
        {
            let dir =
                std::env::temp_dir().join(format!("mr-crash-child-bg-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = run_child("ui-bg-editor", &dir);
            assert!(out.status.success(), "ui-bg-editor failed: {:?}", out);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.is_empty(),
                "background UI panic wrote to stderr during $EDITOR: {stderr:?}"
            );
            assert!(
                !dir.join("log").join("last-crash.txt").exists(),
                "caught background panic must not write last-crash.txt"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 8. Finding #14 & #23: Worker supervisor P6 — caught `#5416` panic (before OR after
        //    the uncaught panic) AND unsupervised background panics cannot clobber the
        //    supervised worker's exact uncaught location.
        {
            let dir =
                std::env::temp_dir().join(format!("mr-crash-child-worker-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = run_child("worker-supervisor", &dir);
            assert!(out.status.success(), "worker-supervisor failed: {:?}", out);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.is_empty(),
                "worker panic must stay silent on stderr: {stderr:?}"
            );
            let note_path = dir.join("log").join("last-crash.txt");
            let parsed = read_note_file(&note_path).expect("supervisor wrote worker note");
            assert_eq!(parsed.part, CrashPart::Worker);
            // Verify exact line of `child_trigger_uncaught_worker_panic`, NOT the line of
            // `child_trigger_caught_paging_panic`.
            let uncaught_fn_line = line_of_fn_panic_in_source(
                include_str!("crash.rs"),
                "fn child_trigger_uncaught_worker_panic",
            );
            let caught_fn_line = line_of_fn_panic_in_source(
                include_str!("crash.rs"),
                "fn child_trigger_caught_paging_panic",
            );
            assert_ne!(uncaught_fn_line, caught_fn_line);
            assert_eq!(
                parsed.location,
                format!("engine/src/crash.rs:{uncaught_fn_line}"),
                "must record exact uncaught worker line, not caught paging line ({caught_fn_line})"
            );
            let raw = std::fs::read_to_string(&note_path).unwrap();
            for secret in forbidden {
                assert!(!raw.contains(secret), "worker note leaked {secret}");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn line_of_fn_panic_in_source(src: &str, fn_sig: &str) -> usize {
        let mut saw_fn = false;
        for (idx, line) in src.lines().enumerate() {
            if line.contains(fn_sig) {
                saw_fn = true;
            } else if saw_fn && line.contains("panic!(") {
                return idx + 1;
            }
        }
        panic!("could not locate panic! inside {fn_sig}");
    }
}
