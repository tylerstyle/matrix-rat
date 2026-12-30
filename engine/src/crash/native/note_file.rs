//! The note on the disk: written with plain system calls, so that the panic hook can do it, and
//! read or removed later without following a link.

use std::ffi::{CStr, CString};
use std::fs::OpenOptions;
use std::io::Read as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;

use crate::crash::{CrashNote, MAX_NOTE_READ_BYTES, MAX_NOTE_WRITE_BYTES};

pub(super) struct NotePaths {
    pub(super) path: CString,
    /// Per-PID temp sibling for the fatal panic hook (`last-crash.txt.<pid>.hook.tmp`).
    pub(super) tmp_hook: CString,
    /// Per-PID temp sibling for `record_worker_panic` (`last-crash.txt.<pid>.worker.tmp`).
    pub(super) tmp_worker: CString,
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

pub(super) fn write_all_fd(fd: libc::c_int, bytes: &[u8]) -> bool {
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
pub(in crate::crash) fn write_note_file_for_test(path: &Path, bytes: &[u8]) -> bool {
    let Some(paths) = NotePaths::from_file(path) else {
        return false;
    };
    write_note_file_raw(&paths.path, &paths.tmp_hook, bytes)
}

/// Test helper: writes raw bytes with an explicit temp suffix (simulating distinct PIDs).
#[cfg(test)]
pub(in crate::crash) fn write_note_file_with_tag_for_test(
    path: &Path,
    tag: &str,
    bytes: &[u8],
) -> bool {
    let Some(paths) = NotePaths::from_file_with_tag(path, tag) else {
        return false;
    };
    write_note_file_raw(&paths.path, &paths.tmp_hook, bytes)
}

#[cfg(test)]
pub(in crate::crash) fn note_tmp_names_for_test(path: &Path) -> Option<(String, String)> {
    let paths = NotePaths::from_file(path)?;
    Some((
        paths.tmp_hook.to_str().ok()?.to_owned(),
        paths.tmp_worker.to_str().ok()?.to_owned(),
    ))
}

#[cfg(test)]
mod tests;
