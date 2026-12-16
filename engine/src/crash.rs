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
//!   of `main()`, writes `<log_dir>/last-crash.txt` (`0600`, `O_NOFOLLOW`, atomic rename)
//!   using pre-computed paths and stack buffers (zero `Mutex` / zero heap allocation in the
//!   hook), and records background-thread panic locations into a lock-free slot so a worker
//!   supervisor calls [`record_worker_panic`] only on uncaught `JoinError::is_panic()`
//!   (never on `catch_unwind` such as `matrix::paging` `#5416`).

use core::fmt::{self, Write as _};

use crate::platform::Platform;

/// Header line of every local crash note.
pub const NOTE_HEADER: &str = "matrix-rat crash note";
/// Browser `localStorage` key storing the latest sanitized crash note.
pub const STORAGE_KEY: &str = "mr.crash_note";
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
    // 4. Relative workspace paths (`engine/src/...`, `web/src/...`, `src/...`).
    if !file.starts_with('/') {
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
    // 8. Generic `/src/` inside an absolute path: keeps `src/...`, leaking no parent dir.
    if let Some(idx) = file.rfind("/src/") {
        return &file[idx + 1..];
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

// --- Native panic hook, lock-free worker slot, and POSIX note persistence ---------------

#[cfg(not(target_family = "wasm"))]
mod native {
    use core::fmt::Write as _;
    use std::cell::Cell;
    use std::ffi::{CStr, CString};
    use std::fs::OpenOptions;
    use std::io::Read as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::path::Path;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering, fence};
    use std::thread::ThreadId;

    use super::{
        CrashNote, CrashPart, MAX_NOTE_READ_BYTES, MAX_NOTE_WRITE_BYTES, MAX_WHERE_LEN, StackBuf,
        format_location_into, format_note_into, now_utc_secs, place,
    };
    use crate::paths::Paths;
    use crate::platform::Platform;

    struct NotePaths {
        path: CString,
        tmp: CString,
    }

    impl NotePaths {
        fn from_file(file: &Path) -> Option<Self> {
            let mut tmp_os = file.as_os_str().to_os_string();
            tmp_os.push(".tmp");
            let path = CString::new(file.as_os_str().as_bytes()).ok()?;
            let tmp = CString::new(tmp_os.as_bytes()).ok()?;
            Some(Self { path, tmp })
        }
    }

    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static MAIN_THREAD: OnceLock<ThreadId> = OnceLock::new();
    static ACTIVE_PART: AtomicU8 = AtomicU8::new(CrashPart::Cli as u8);
    static NOTE_PATHS: OnceLock<NotePaths> = OnceLock::new();

    /// Lock-free, heap-free single-slot stash for the most recent background-thread panic
    /// location (`place:line` + UTC unix seconds). Zero `Mutex`es so it can never poison or
    /// deadlock inside the panic hook, and never writes `last-crash.txt` directly — a worker
    /// supervisor calls [`record_worker_panic`] only on uncaught `JoinError::is_panic()`,
    /// preventing false notes from `catch_unwind` (such as `matrix::paging` `#5416`).
    struct WorkerPanicSlot {
        /// `0` = empty; even `> 0` = published snapshot; odd = writer in progress.
        seq: AtomicU64,
        len: AtomicUsize,
        when_secs: AtomicU64,
        has_when: AtomicBool,
        location: [AtomicU8; MAX_WHERE_LEN],
    }

    impl WorkerPanicSlot {
        const fn new() -> Self {
            const ZERO: AtomicU8 = AtomicU8::new(0);
            Self {
                seq: AtomicU64::new(0),
                len: AtomicUsize::new(0),
                when_secs: AtomicU64::new(0),
                has_when: AtomicBool::new(false),
                location: [ZERO; MAX_WHERE_LEN],
            }
        }

        fn store(&self, location: &[u8], when_secs: Option<u64>) {
            let cur = self.seq.load(Ordering::Acquire);
            if cur & 1 != 0 {
                // Another thread is mid-write; never spin inside a panic hook.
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
                    return Some((n, when));
                }
            }
            None
        }
    }

    static WORKER_PANIC_SLOT: WorkerPanicSlot = WorkerPanicSlot::new();

    thread_local! {
        /// Prevents re-entrant hook execution / double-panic aborts.
        static IN_HOOK: Cell<bool> = const { Cell::new(false) };
    }

    struct ResetInHook;
    impl Drop for ResetInHook {
        fn drop(&mut self) {
            IN_HOOK.with(|flag| flag.set(false));
        }
    }

    /// What the unified panic hook does for `(part, on_interface)`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum HookAction {
        /// Interactive TUI main thread panicked: restore terminal, write `last-crash.txt`,
        /// print one sanitized stderr line, log `place:line`.
        UiFatal,
        /// Background thread in UI / `serve` / `mcp` panicked: log `place:line` and stash
        /// in `WORKER_PANIC_SLOT` only. Zero stdout/stderr, zero `restore()`, zero note
        /// file yet (avoids corrupting `$EDITOR` and avoids false notes on `catch_unwind`).
        Background,
        /// Main thread of `serve` / `mcp` / `cli` / `doctor`, or any thread of
        /// `push-gateway`: restore terminal if active (e.g. `doctor` probe), write
        /// `last-crash.txt` if a note path was configured, print one sanitized stderr
        /// line, log `place:line`.
        ProcessFatal,
    }

    pub(super) const fn hook_action(part: CrashPart, on_interface: bool) -> HookAction {
        match (part, on_interface) {
            (CrashPart::Ui, true) => HookAction::UiFatal,
            (CrashPart::Ui | CrashPart::Serve | CrashPart::Mcp, false) => HookAction::Background,
            (CrashPart::Serve | CrashPart::Mcp | CrashPart::Cli | CrashPart::Doctor, true)
            | (
                CrashPart::PushGateway
                | CrashPart::Worker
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
    /// the main/interface thread. Safe to call again (subsequent calls only update the part).
    pub fn install_panic_hook(initial_part: CrashPart) {
        ACTIVE_PART.store(initial_part as u8, Ordering::Release);
        if INSTALLED.swap(true, Ordering::SeqCst) {
            return;
        }
        let main_id = std::thread::current().id();
        let _ = MAIN_THREAD.set(main_id);
        std::panic::set_hook(Box::new(move |info| {
            let reentered = IN_HOOK.with(|flag| flag.replace(true));
            if reentered {
                return;
            }
            let _reset = ResetInHook;

            let file = info.location().map(std::panic::Location::file);
            let line = info.location().map(std::panic::Location::line);
            let when = now_utc_secs();
            let mut loc = StackBuf::<MAX_WHERE_LEN>::new();
            format_location_into(&mut loc, file, line);

            let part = CrashPart::from_u8(ACTIVE_PART.load(Ordering::Acquire));
            let on_interface = std::thread::current().id() == main_id;

            match hook_action(part, on_interface) {
                HookAction::UiFatal => {
                    crate::shell::terminal::restore();
                    let saved = write_global_note(part, loc.as_str(), when);
                    write_stderr_line(loc.as_str(), saved);
                    log_panic(file, line);
                }
                HookAction::Background => {
                    WORKER_PANIC_SLOT.store(loc.as_bytes(), when);
                    log_panic(file, line);
                }
                HookAction::ProcessFatal => {
                    if on_interface {
                        // Idempotent no-op unless e.g. `doctor` entered raw mode.
                        crate::shell::terminal::restore();
                    }
                    let saved = write_global_note(part, loc.as_str(), when);
                    write_stderr_line(loc.as_str(), saved);
                    log_panic(file, line);
                }
            }
        }));
    }

    /// Updates the component name recorded in the panic hook once CLI args are parsed.
    pub fn set_part(part: CrashPart) {
        ACTIVE_PART.store(part as u8, Ordering::Release);
    }

    /// Pre-computes the `<log_dir>/last-crash.txt` and `.tmp` `CString`s into a `OnceLock`
    /// so the panic hook writes the note with zero heap allocation and zero `Mutex` locks.
    /// Never creates directories (caller creates them for `ui`/`serve`; `push-gateway`,
    /// `doctor`, and `--demo` intentionally skip calling this).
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
        write_global_note(part, loc_str, when)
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
        write_note_file_raw(&paths.path, &paths.tmp, buf.as_bytes())
    }

    #[cfg(test)]
    pub(super) fn stash_worker_panic_for_test(
        file: Option<&str>,
        line: Option<u32>,
        when: Option<u64>,
    ) {
        let mut loc = StackBuf::<MAX_WHERE_LEN>::new();
        format_location_into(&mut loc, file, line);
        WORKER_PANIC_SLOT.store(loc.as_bytes(), when);
    }

    fn log_panic(file: Option<&str>, line: Option<u32>) {
        match (file, line) {
            (Some(file), Some(line)) => tracing::error!(file = place(file), line, "panic"),
            _ => tracing::error!("panic"),
        }
    }

    fn write_global_note(part: CrashPart, location: &str, when: Option<u64>) -> bool {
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
        write_note_file_raw(&paths.path, &paths.tmp, buf.as_bytes())
    }

    fn write_stderr_line(location: &str, saved: bool) {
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
    /// Strictly read-only, refuses symlinks (`O_NOFOLLOW`) and non-regular files, caps read
    /// at [`MAX_NOTE_READ_BYTES`], and rejects anything failing [`CrashNote::parse`].
    pub fn read_note_file(path: &Path) -> Option<CrashNote> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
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

    /// Removes `<log_dir>/last-crash.txt` without following symlinks. Ignores missing files.
    pub fn remove_note_file(path: &Path) {
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && !meta.is_dir()
        {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Test helper: writes raw bytes via [`write_note_file_raw`] for unit tests.
    #[cfg(test)]
    pub(super) fn write_note_file_for_test(path: &Path, bytes: &[u8]) -> bool {
        let Some(paths) = NotePaths::from_file(path) else {
            return false;
        };
        write_note_file_raw(&paths.path, &paths.tmp, bytes)
    }
}

#[cfg(not(target_family = "wasm"))]
pub use native::{
    install_panic_hook, read_note_file, record_worker_panic, record_worker_panic_for,
    remove_note_file, set_note_path, set_part,
};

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
        assert_eq!(place(""), "unknown");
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
        // released) is ALWAYS Background: zero restore, zero stdout/stderr.
        assert_eq!(hook_action(CrashPart::Ui, false), HookAction::Background);
        assert_eq!(
            hook_action(CrashPart::Serve, true),
            HookAction::ProcessFatal
        );
        assert_eq!(hook_action(CrashPart::Serve, false), HookAction::Background);
        assert_eq!(hook_action(CrashPart::Mcp, true), HookAction::ProcessFatal);
        assert_eq!(hook_action(CrashPart::Mcp, false), HookAction::Background);
        assert_eq!(hook_action(CrashPart::Cli, true), HookAction::ProcessFatal);
        assert_eq!(
            hook_action(CrashPart::Doctor, true),
            HookAction::ProcessFatal
        );
        // PushGateway handles requests on tokio workers too: always sanitized stderr, no file.
        assert_eq!(
            hook_action(CrashPart::PushGateway, true),
            HookAction::ProcessFatal
        );
        assert_eq!(
            hook_action(CrashPart::PushGateway, false),
            HookAction::ProcessFatal
        );
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn native_note_file_enforces_0600_and_refuses_symlinks_and_oversize() {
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

        // Pre-plant a symlink at both `last-crash.txt` and `last-crash.txt.tmp`.
        std::os::unix::fs::symlink(&target, &file).unwrap();
        std::os::unix::fs::symlink(&target, dir.join("last-crash.txt.tmp")).unwrap();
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

        // Remove cleans up cleanly.
        remove_note_file(&file);
        assert!(!file.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn worker_panic_slot_writes_only_when_supervisor_records_uncaught_panic() {
        let dir = std::env::temp_dir().join(format!("mr-crash-slot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("last-crash.txt");

        // Stashing a location (as the panic hook does before `catch_unwind`) writes NO file.
        native::stash_worker_panic_for_test(
            Some("/nix/store/abc-matrix-rat/engine/src/matrix/paging.rs"),
            Some(162),
            Some(1_797_430_925),
        );
        assert!(!file.exists());

        // A later uncaught panic overwrites the slot, and the supervisor writes `part: worker`.
        native::stash_worker_panic_for_test(
            Some("/build/source/engine/src/matrix/mod.rs"),
            Some(2500),
            Some(1_797_430_930),
        );
        assert!(native::record_worker_panic_to(&file, CrashPart::Worker));
        let note = read_note_file(&file).expect("worker crash note written");
        assert_eq!(note.part, CrashPart::Worker);
        assert_eq!(note.location, "engine/src/matrix/mod.rs:2500");
        assert_eq!(note.when, "2026-12-16T14:22:10Z");

        let _ = std::fs::remove_dir_all(&dir);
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
                    let _ = std::panic::catch_unwind(|| {
                        panic!("{canary}");
                    });
                });
                handle.join().unwrap();
            }
            "worker-supervisor" => {
                std::fs::create_dir_all(&paths.log_dir).unwrap();
                install_panic_hook(CrashPart::Ui);
                set_note_path(&paths);
                // 1. Caught panic (`matrix::paging` #5416) on background thread -> no note.
                let caught = std::thread::spawn(move || {
                    let _ = std::panic::catch_unwind(|| {
                        panic!("{canary}");
                    });
                });
                caught.join().unwrap();
                assert!(!paths.crash_note_file().exists());
                // 2. Uncaught panic on background thread -> supervisor records `part: worker`.
                let uncaught = std::thread::spawn(move || {
                    panic!("{canary}");
                });
                assert!(uncaught.join().is_err());
                assert!(record_worker_panic());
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
        let run_child = |mode: &str, dir: &std::path::Path| {
            Command::new(&exe)
                .args(["--exact", "crash::tests::child_panic_helper", "--nocapture"])
                .env("MR_CRASH_CHILD_MODE", mode)
                .env("MR_CRASH_CHILD_DIR", dir)
                .output()
                .expect("spawn child test")
        };

        let forbidden = [
            "CANARY_SECRET_BODY",
            "@alice",
            "secret.org",
            "/home/alice",
            "private.key",
        ];

        // 1. UI, Serve, MCP: sanitized stderr, sanitized log, 0600 last-crash.txt, zero canary.
        for (mode, expected_part) in [
            ("ui", CrashPart::Ui),
            ("serve", CrashPart::Serve),
            ("mcp", CrashPart::Mcp),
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
                // MCP speaks JSON-RPC on stdout: panic hook must never emit non-test output,
                // and zero canary on stdout.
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
            // Check log files contain zero canary.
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

        // 2. PushGateway: sanitized stderr on background panic, zero canary, NO crash file.
        {
            let dir =
                std::env::temp_dir().join(format!("mr-crash-child-pg-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = run_child("push-gateway", &dir);
            assert!(out.status.success(), "push-gateway helper caught join");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("engine/src/crash.rs:"),
                "push-gateway stderr missing place: {stderr}"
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

        // 3. Background panic while `$EDITOR` is active (A7-2): zero stderr, zero note file.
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

        // 4. Worker supervisor P6: caught panic writes nothing; uncaught + `record_worker_panic`
        //    writes sanitized `part: worker` note with zero stderr and zero canary.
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
            assert!(parsed.location.starts_with("engine/src/crash.rs:"));
            let raw = std::fs::read_to_string(&note_path).unwrap();
            for secret in forbidden {
                assert!(!raw.contains(secret), "worker note leaked {secret}");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
