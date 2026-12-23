//! A folder that is opened once, when the program starts, and what is done in it by
//! name: for the files that a client of the agent socket saves ([`keep`](super::keep))
//! and for those it sends ([`take`](super::take)).
//!
//! A file is always reached from the open folder, not by the folder's path: whatever is
//! done to that path afterwards (the folder is moved, or a link to another place is put
//! where it was), nothing outside the folder that was opened is written or read. A file
//! in a folder below it is reached without following a link, neither as the file nor on
//! the way there.

use std::ffi::{CString, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Result as IoResult};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// How a file is opened to be read, wherever it is: no link is followed, and what is no
/// plain file (a pipe that nobody writes to, a terminal) is not waited for.
pub const READ: libc::c_int = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY;

/// A folder, as it was found at the start.
pub struct OpenFolder {
    /// Its real path: absolute, and without links in it at the time.
    path: PathBuf,
    open: File,
    /// Which folder it is: the device and the number on it.
    is: (u64, u64),
}

/// Hand-written: where it is stays out of logs.
impl std::fmt::Debug for OpenFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpenFolder")
    }
}

impl OpenFolder {
    /// Opens the folder `path`, which has to be there: none is made. The answer for the
    /// user names no path but says what is wrong with it.
    pub fn open(path: &Path) -> Result<Self, String> {
        let real = std::fs::canonicalize(path)
            .map_err(|err| format!("the folder cannot be used: {}", err.kind()))?;
        // Its path is told to an agent, in JSON.
        if real
            .to_str()
            .is_none_or(|path| path.contains(char::is_control))
        {
            return Err("the folder cannot be used: its path is not plain text".to_owned());
        }
        let open = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&real)
            .map_err(|err| format!("the folder cannot be used: {}", err.kind()))?;
        let about = open
            .metadata()
            .map_err(|err| format!("the folder cannot be used: {}", err.kind()))?;
        // Whoever may put files there may also change which file a name leads to, unless
        // the folder is one like /tmp, where only its owner may.
        if about.mode() & 0o002 != 0 && about.mode() & 0o1000 == 0 {
            return Err("the folder cannot be used: everyone can write into it".to_owned());
        }
        Ok(Self {
            path: real,
            open,
            is: (about.dev(), about.ino()),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether `other` is this very folder.
    pub fn same(&self, other: &Self) -> bool {
        self.is == other.is
    }

    /// Whether the folder still is where its path says.
    pub fn in_place(&self) -> bool {
        std::fs::metadata(&self.path).is_ok_and(|about| (about.dev(), about.ino()) == self.is)
    }

    /// A new file that only the user may read; never one that is there, nor a link.
    pub fn create(&self, name: &str) -> IoResult<File> {
        let flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        open_at(self.open.as_raw_fd(), &text(name.as_bytes())?, flags)
    }

    /// Fails if the name `to` is taken, by a link too.
    pub fn link(&self, from: &str, to: &str) -> IoResult<()> {
        let folder = self.open.as_raw_fd();
        let (from, to) = (text(from.as_bytes())?, text(to.as_bytes())?);
        // SAFETY: an open folder and strings that end, see below.
        done(unsafe { libc::linkat(folder, from.as_ptr(), folder, to.as_ptr(), 0) })
    }

    pub fn rename(&self, from: &str, to: &str) -> IoResult<()> {
        let folder = self.open.as_raw_fd();
        let (from, to) = (text(from.as_bytes())?, text(to.as_bytes())?);
        // SAFETY: an open folder and strings that end, see below.
        done(unsafe { libc::renameat(folder, from.as_ptr(), folder, to.as_ptr()) })
    }

    pub fn remove(&self, name: &str) -> IoResult<()> {
        let name = text(name.as_bytes())?;
        // SAFETY: an open folder and a string that ends, see below.
        done(unsafe { libc::unlinkat(self.open.as_raw_fd(), name.as_ptr(), 0) })
    }

    /// Opens what `parts` lead to (the folders on the way, then the file) for reading.
    /// Each part is one name: nothing here leads up or anywhere else. What was opened
    /// need not be a plain file; that is for the caller to ask of it.
    pub fn read(&self, parts: &[&OsStr]) -> IoResult<File> {
        #[cfg(target_os = "linux")]
        match at_once(self.open.as_raw_fd(), names(parts)?) {
            // A kernel from before 5.6, or a sandbox that lets no call through that it
            // does not know.
            Err(err) if matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EPERM)) => {}
            opened => return opened,
        }
        self.read_part_by_part(parts)
    }

    /// The same with one call for each part, for systems that have none for all of it:
    /// every folder on the way is opened from the one before it, and a link is not taken
    /// for a folder.
    pub fn read_part_by_part(&self, parts: &[&OsStr]) -> IoResult<File> {
        let (name, way) = names(parts)?.split_last().ok_or(ErrorKind::InvalidInput)?;
        let mut at: Option<File> = None;
        for part in way {
            let from = at.as_ref().unwrap_or(&self.open).as_raw_fd();
            let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            at = Some(open_at(from, &text(part.as_bytes())?, flags)?);
        }
        let from = at.as_ref().unwrap_or(&self.open).as_raw_fd();
        let flags = libc::O_RDONLY | libc::O_CLOEXEC | READ;
        open_at(from, &text(name.as_bytes())?, flags)
    }
}

/// `parts`, if each of them is the name of something in a folder.
fn names<'a, 'b>(parts: &'a [&'b OsStr]) -> IoResult<&'a [&'b OsStr]> {
    let name = |part: &&OsStr| {
        let part = part.as_bytes();
        !matches!(part, b"" | b"." | b"..") && !part.contains(&b'/')
    };
    if parts.is_empty() || !parts.iter().all(name) {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(parts)
}

/// Opens the file with one call that keeps to what is below the folder and follows no
/// link anywhere on the way.
#[cfg(target_os = "linux")]
fn at_once(folder: RawFd, parts: &[&OsStr]) -> IoResult<File> {
    let path = text(parts.join(OsStr::new("/")).as_bytes())?;
    // SAFETY: three numbers, for which zero is a value.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_RDONLY | libc::O_CLOEXEC | READ) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    // SAFETY: an open folder, a string that ends, and a structure of the size that is
    // said; all of them outlive the call.
    let file = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            folder,
            path.as_ptr(),
            &raw const how,
            size_of::<libc::open_how>(),
        )
    };
    match RawFd::try_from(file) {
        // SAFETY: just opened, and nobody else has it.
        Ok(file) if file >= 0 => Ok(unsafe { File::from_raw_fd(file) }),
        _ => Err(Error::last_os_error()),
    }
}

// The calls that name a file by an open folder. The standard library has none of them.
// Each gets a folder that is open (it belongs to an `OpenFolder`, or to a `File` that is
// held meanwhile) and names that end with a zero byte (`CString`).

fn text(name: &[u8]) -> IoResult<CString> {
    CString::new(name).map_err(|_| ErrorKind::InvalidInput.into())
}

fn done(answer: libc::c_int) -> IoResult<()> {
    if answer == 0 {
        Ok(())
    } else {
        Err(Error::last_os_error())
    }
}

/// Opens `name` in `folder`; a file that is made is the user's alone (mode 0600).
fn open_at(folder: RawFd, name: &CString, flags: libc::c_int) -> IoResult<File> {
    // SAFETY: an open folder and a string that ends, see above.
    let file = unsafe { libc::openat(folder, name.as_ptr(), flags, 0o600 as libc::c_uint) };
    if file < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: just opened, and nobody else has it.
    Ok(unsafe { File::from_raw_fd(file) })
}
