//! The crash note: eight lines, of which each may hold only what is on a list. It is put together
//! without asking for memory, since the terminal's panic hook does that too, and read back as
//! strictly as it is written.

use core::fmt::{self, Write as _};

use super::place::{basename, place};
use super::{MAX_NOTE_READ_BYTES, MAX_NOTE_WRITE_BYTES, MAX_WHERE_LEN, NOTE_HEADER};
use crate::platform::Platform;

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
    pub(super) const fn from_u8(raw: u8) -> Self {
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
pub(super) fn format_location_into(
    buf: &mut StackBuf<MAX_WHERE_LEN>,
    file: Option<&str>,
    line: Option<u32>,
) {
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

pub(super) fn format_note_into(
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

pub(super) struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackBuf<N> {
    pub(super) const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    pub(super) fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    pub(super) fn as_str(&self) -> &str {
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

#[cfg(test)]
mod tests;
