//! Writing files on this machine: private (0600), never over an existing file, and
//! under their name only when they are complete.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use super::safe_name;

/// Process-wide registry of `.matrix-rat-*.part` files currently held open by `write_new`
/// or `NewFile`, so quit cleanup can unlink any partial file whose blocking thread was
/// cut short by `runtime.shutdown_timeout`.
static ACTIVE_PARTIALS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

pub(crate) fn register_partial(path: &Path) {
    crate::locks::lock_or_recover(&ACTIVE_PARTIALS).insert(path.to_path_buf());
}

pub(crate) fn unregister_partial(path: &Path) {
    crate::locks::lock_or_recover(&ACTIVE_PARTIALS).remove(path);
}

/// Removes any `.matrix-rat-*.part` files still registered by blocking save/archive
/// threads that outlived `runtime.shutdown_timeout`, bounded by `timeout` so a hung
/// network mount cannot keep the process alive at quit.
pub fn remove_active_partials_bounded(timeout: Duration) {
    remove_active_partials_matching(timeout, |_| true);
}

fn remove_active_partials_matching(
    timeout: Duration,
    mut should_remove: impl FnMut(&Path) -> bool,
) {
    let paths: Vec<PathBuf> = {
        let mut active = crate::locks::lock_or_recover(&ACTIVE_PARTIALS);
        let matching: Vec<PathBuf> = active
            .iter()
            .filter(|path| should_remove(path))
            .cloned()
            .collect();
        for path in &matching {
            active.remove(path);
        }
        matching
    };
    if paths.is_empty() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("mr-part-cleanup".to_owned())
        .spawn(move || {
            for path in paths {
                let _ = std::fs::remove_file(&path);
            }
            let _ = tx.send(());
        });
    let _ = rx.recv_timeout(timeout);
}

struct PartialGuard(PathBuf);

impl Drop for PartialGuard {
    fn drop(&mut self) {
        unregister_partial(&self.0);
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Writes `bytes` into `dir` under `name`, or `name (1)`, `name (2)`… if that exists:
/// nothing is ever overwritten, no link is followed, and the file appears under its
/// name only when it is complete. Only the user may read it (mode 0600), like
/// [`NewFile`], since saved attachments may come from encrypted rooms.
pub fn write_new(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::ErrorKind::AlreadyExists;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(dir)?;
    let name = safe_name(name);
    // The data goes into a new hidden file first (never an existing one).
    let mut partial = None;
    for attempt in 0..100u32 {
        let nanos = crate::time::SystemTime::now()
            .duration_since(crate::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let path = dir.join(format!(
            "{PARTIAL}{}-{nanos}-{attempt}.part",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => {
                partial = Some((path, file));
                break;
            }
            Err(err) if err.kind() == AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    let Some((partial, mut file)) = partial else {
        return Err(std::io::Error::other("could not create a temporary file"));
    };
    register_partial(&partial);
    let guard = PartialGuard(partial);
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| publish(dir, &name, &guard.0))
}

/// A private file that is written piece by piece: it appears in `dir` under its name
/// (or `name (1)`, `name (2)`… where that is taken) only when [`NewFile::finish`] is
/// called, complete. Nothing is overwritten and no link is followed, as with
/// [`write_new`]. Only the user may read it (mode 0600): it holds the text of a room
/// that may be encrypted. Dropped before it is finished, nothing of it stays.
pub struct NewFile {
    dir: PathBuf,
    name: String,
    partial: PathBuf,
    file: std::io::BufWriter<std::fs::File>,
}

impl NewFile {
    pub fn create(dir: &Path, name: &str) -> std::io::Result<Self> {
        use std::io::ErrorKind::AlreadyExists;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::create_dir_all(dir)?;
        for attempt in 0..100u32 {
            let nanos = crate::time::SystemTime::now()
                .duration_since(crate::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let partial = dir.join(format!(
                "{PARTIAL}{}-{nanos}-{attempt}.part",
                std::process::id()
            ));
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&partial)
            {
                Ok(file) => {
                    register_partial(&partial);
                    return Ok(Self {
                        dir: dir.to_owned(),
                        name: safe_name(name),
                        partial,
                        file: std::io::BufWriter::new(file),
                    });
                }
                Err(err) if err.kind() == AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(std::io::Error::other("could not create a temporary file"))
    }

    /// Everything is written: the file gets its name, which is returned.
    pub fn finish(mut self) -> std::io::Result<PathBuf> {
        self.file.flush()?;
        self.file.get_ref().sync_all()?;
        // The partial file is removed when `self` is dropped, here as on an error.
        publish(&self.dir, &self.name, &self.partial)
    }
}

impl Write for NewFile {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.file.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl Drop for NewFile {
    fn drop(&mut self) {
        unregister_partial(&self.partial);
        let _ = std::fs::remove_file(&self.partial);
    }
}

/// The start of the name of a file being written (`.matrix-rat-<pid>-<nanos>-<attempt>.part`).
const PARTIAL: &str = ".matrix-rat-";

/// Such a name, for those who write such a file themselves (`agent::keep`):
/// [`remove_leftovers`] knows it.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn partial_name(attempt: u32) -> String {
    let nanos = crate::time::SystemTime::now()
        .duration_since(crate::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!("{PARTIAL}{}-{nanos}-{attempt}.part", std::process::id())
}

/// Removes what a run of ours that was killed while writing left in `dir`: hidden
/// `.part` files, which hold a decrypted attachment or archive. Only those of a process
/// that is gone: one of a matrix-rat that runs now is being written.
pub fn remove_leftovers(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // A name that is not UTF-8 is none of ours.
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(leftover_pid) else {
            continue;
        };
        // The kind of the entry itself: a link or a folder of that name is not ours.
        if entry.file_type().is_ok_and(|kind| kind.is_file()) && !runs(pid) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The process number in the name of a file [`write_new`] or [`NewFile`] writes, if
/// `name` is one: three numbers written as they write them (digits only: no sign), the
/// first a process number there can be (above 0, within `pid_t`). Anything else only
/// looks alike, and is left alone.
fn leftover_pid(name: &str) -> Option<u32> {
    let number = |part: &str| {
        (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse::<u32>().ok())
            .flatten()
    };
    let rest = name.strip_prefix(PARTIAL)?.strip_suffix(".part")?;
    let mut parts = rest.split('-');
    let pid = number(parts.next()?)?;
    number(parts.next()?)?;
    number(parts.next()?)?;
    if parts.next().is_some() || pid == 0 || libc::pid_t::try_from(pid).is_err() {
        return None;
    }
    Some(pid)
}

/// Whether a process with this number runs (or may: one of another user's is there).
fn runs(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: a plain system call; signal 0 sends nothing, it only asks whether the
    // process is there.
    let answer = unsafe { libc::kill(pid, 0) };
    answer == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Gives the finished file its name. A hard link fails if the name is taken (by
/// anything, links included) and never shows a half-written file.
fn publish(dir: &Path, name: &str, partial: &Path) -> std::io::Result<PathBuf> {
    use std::io::ErrorKind::AlreadyExists;
    use std::os::unix::fs::OpenOptionsExt;
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    for n in 0..10_000 {
        let candidate = if n == 0 {
            dir.join(name)
        } else {
            dir.join(format!("{stem} ({n}){extension}"))
        };
        match std::fs::hard_link(partial, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == AlreadyExists => continue,
            Err(_) => {}
        }
        // File systems without hard links (FAT, some network shares): reserve the
        // name with a new empty file, then move the data onto it.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(_) => {}
            Err(err) if err.kind() == AlreadyExists => continue,
            Err(err) => return Err(err),
        }
        return match std::fs::rename(partial, &candidate) {
            Ok(()) => Ok(candidate),
            Err(err) => {
                let _ = std::fs::remove_file(&candidate);
                Err(err)
            }
        };
    }
    Err(std::io::Error::other("too many files with this name"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a killed run left while writing (a hidden, decrypted `.part`) goes at the
    /// next start; one being written by a run that is alive stays, and so do files that
    /// only look alike: another number than a process can have (a sign, 0, beyond
    /// `pid_t`), a link, a folder. Before, they were never removed; then, those with
    /// such numbers were.
    #[test]
    fn partial_files_of_a_run_that_is_gone_are_removed() {
        let dir = std::env::temp_dir().join(format!("matrix-rat-leftovers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A process that has ended: its number is free (until it is given out again,
        // which in this instant is as good as impossible).
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let _ = child.wait();
        let gone = child.id();
        let left = dir.join(format!(".matrix-rat-{gone}-123-0.part"));
        let ours = dir.join(format!(".matrix-rat-{}-456-1.part", std::process::id()));
        let alike = dir.join(format!(".matrix-rat-{gone}-x-0.part"));
        let mine = dir.join("holiday.part");
        let signed = dir.join(format!(".matrix-rat-+{gone}-+1-+0.part"));
        let zero = dir.join(".matrix-rat-0-1-0.part");
        let beyond = dir.join(format!(
            ".matrix-rat-{}-1-0.part",
            u64::from(i32::MAX.unsigned_abs()) + 1
        ));
        let largest = dir.join(format!(".matrix-rat-{}-1-0.part", u32::MAX));
        let looks_alike = [&alike, &mine, &signed, &zero, &beyond, &largest];
        for path in [&left, &ours].into_iter().chain(looks_alike) {
            std::fs::write(path, b"data").unwrap();
        }
        let folder = dir.join(format!(".matrix-rat-{gone}-1-1.part"));
        std::fs::create_dir(&folder).unwrap();
        let target = dir.join("target.txt");
        std::fs::write(&target, b"kept").unwrap();
        let link = dir.join(format!(".matrix-rat-{gone}-7-0.part"));
        std::os::unix::fs::symlink(&target, &link).unwrap();
        remove_leftovers(&dir);
        assert!(!left.exists());
        assert!(ours.exists() && folder.exists());
        for path in looks_alike {
            assert!(path.exists(), "{}", path.display());
        }
        assert!(link.symlink_metadata().is_ok() && target.exists());
        // A file that is being written right now is not taken for one.
        let file = NewFile::create(&dir, "notes.md").unwrap();
        remove_leftovers(&dir);
        assert!(file.finish().unwrap().exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_is_overwritten() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("matrix-rat-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = write_new(&dir, "note.txt", b"one").unwrap();
        let second = write_new(&dir, "note.txt", b"two").unwrap();
        let third = write_new(&dir, "../note.txt", b"three").unwrap();
        assert_eq!(first, dir.join("note.txt"));
        assert_eq!(second, dir.join("note (1).txt"));
        assert_eq!(third, dir.join("note (2).txt"));
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        assert_eq!(std::fs::read(&third).unwrap(), b"three");
        assert_eq!(
            std::fs::metadata(&first).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&second).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(write_new(&dir, "README", b"x").unwrap(), dir.join("README"));
        assert_eq!(
            write_new(&dir, "README", b"x").unwrap(),
            dir.join("README (1)")
        );
        // A link in the folder is neither followed nor replaced.
        let target = dir.join("target");
        std::fs::write(&target, b"precious").unwrap();
        std::os::unix::fs::symlink(&target, dir.join("link.txt")).unwrap();
        let beside = write_new(&dir, "link.txt", b"new").unwrap();
        assert_eq!(beside, dir.join("link (1).txt"));
        assert_eq!(std::fs::read(&target).unwrap(), b"precious");
        // No partial files are left behind.
        let leftovers = std::fs::read_dir(&dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".part")
            })
            .count();
        assert_eq!(leftovers, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_written_piece_by_piece_is_private_whole_and_never_in_the_way() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("matrix-rat-newfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let names = |dir: &Path| {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };

        let mut file = NewFile::create(&dir, "../room.md").unwrap();
        file.write_all(b"one\n").unwrap();
        // Not under its name before it is complete.
        assert!(!dir.join("room.md").exists());
        file.write_all(b"two\n").unwrap();
        let first = file.finish().unwrap();
        assert_eq!(first, dir.join("room.md"));
        assert_eq!(std::fs::read(&first).unwrap(), b"one\ntwo\n");
        let mode = std::fs::metadata(&first).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        // The name is taken: the next one goes beside it, as private.
        let mut file = NewFile::create(&dir, "room.md").unwrap();
        file.write_all(b"three").unwrap();
        let second = file.finish().unwrap();
        assert_eq!(second, dir.join("room (1).md"));
        assert_eq!(std::fs::read(&first).unwrap(), b"one\ntwo\n");
        let mode = std::fs::metadata(&second).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        // Given up: nothing of it stays.
        let mut file = NewFile::create(&dir, "gone.md").unwrap();
        file.write_all(b"half").unwrap();
        drop(file);
        assert_eq!(names(&dir), ["room (1).md", "room.md"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_active_partials_unlinks_abandoned_part_files() {
        let dir =
            std::env::temp_dir().join(format!("matrix-rat-abandoned-part-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut file = NewFile::create(&dir, "cut-short.bin").unwrap();
        file.write_all(b"partial secret bytes").unwrap();
        let part_path = file.partial.clone();
        // Simulate a blocking save thread cut short by `runtime.shutdown_timeout`, where
        // `NewFile::drop` never gets to run.
        std::mem::forget(file);
        assert!(part_path.exists(), ".part file should exist before cleanup");
        remove_active_partials_matching(Duration::from_secs(1), |path| path.starts_with(&dir));
        assert!(
            !part_path.exists(),
            "quit cleanup must unlink abandoned .part files"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
