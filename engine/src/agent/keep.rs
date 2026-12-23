//! Where a client of the agent socket puts the files it downloads: one folder, named by
//! the user when the program starts, and nowhere else.
//!
//! The folder is opened once, and every file is made relative to that open folder, not
//! by its path (see [`folder`](super::folder)). If the path no longer leads to the
//! folder, nothing is written at all: whoever is told the path of a file has to find it
//! there.
//!
//! A file is new, always: nothing is overwritten, no link is followed, only the user may
//! read it (mode 0600), and it stands under its name only when it is complete. Its name
//! is made here, from the time and the message's id. What the sender calls the file is
//! no part of it.

use std::fs::File;
use std::io::{Error, ErrorKind, Result as IoResult, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use super::folder::OpenFolder;
use crate::files;

/// The folder, as it was found at the start.
pub struct Folder(OpenFolder);

/// Hand-written: where it is stays out of logs.
impl std::fmt::Debug for Folder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Folder")
    }
}

/// Why a file was not kept. None of it is left then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotKept {
    /// The folder is no longer where it was at the start.
    Gone,
    /// Whoever wanted the file no longer waits for it.
    Unwanted,
    Failed(ErrorKind),
}

impl NotKept {
    /// What the caller is told. It names no path.
    pub fn message(self) -> String {
        match self {
            Self::Gone => "the folder for files was moved, removed or replaced since this \
                           program started; nothing was saved"
                .to_owned(),
            Self::Unwanted => "the download was cancelled; nothing was saved".to_owned(),
            Self::Failed(kind) => format!("could not save the file: {kind}"),
        }
    }
}

impl From<Error> for NotKept {
    fn from(err: Error) -> Self {
        Self::Failed(err.kind())
    }
}

impl Folder {
    /// Opens the folder `path`, which has to be there: none is made. The answer for the
    /// user names no path but says what is wrong with it.
    pub fn open(path: &Path) -> Result<Self, String> {
        let folder = OpenFolder::open(path)?;
        // What a run that was killed while it wrote has left.
        files::remove_leftovers(folder.path());
        Ok(Self(folder))
    }

    /// Whether the folder still is where its path says.
    fn in_place(&self) -> Result<(), NotKept> {
        if self.0.in_place() {
            Ok(())
        } else {
            Err(NotKept::Gone)
        }
    }

    /// Puts `bytes`, the file of the message `event_id`, into the folder as a new file
    /// with the ending `ending`, and returns its path. `unwanted`: turns true when
    /// nobody waits for it any more; it does not get its name then.
    ///
    /// Waits for the disk: not for a thread that must not.
    pub fn keep(
        &self,
        event_id: &str,
        ending: &str,
        bytes: &[u8],
        unwanted: &AtomicBool,
    ) -> Result<PathBuf, NotKept> {
        let now = crate::time::Zone::Local.now();
        let stem = stem(&now.strftime("%Y%m%d-%H%M%S").to_string(), event_id);
        self.keep_as(&stem, ending, unwanted, |file| {
            for piece in bytes.chunks(1024 * 1024) {
                if unwanted.load(Ordering::Acquire) {
                    return Ok(());
                }
                file.write_all(piece)?;
            }
            file.sync_all()
        })
    }

    fn keep_as(
        &self,
        stem: &str,
        ending: &str,
        unwanted: &AtomicBool,
        write: impl FnOnce(&mut File) -> IoResult<()>,
    ) -> Result<PathBuf, NotKept> {
        self.in_place()?;
        let (partial, mut file) = self.partial()?;
        write(&mut file)?;
        if unwanted.load(Ordering::Acquire) {
            return Err(NotKept::Unwanted);
        }
        self.in_place()?;
        let name = self.name(&partial, stem, ending)?;
        // It moved in that very moment: then the path that would be told is wrong.
        if let Err(gone) = self.in_place() {
            let _ = self.0.remove(&name);
            return Err(gone);
        }
        Ok(self.0.path().join(name))
    }

    /// A new hidden file for the bytes. It is removed when the first part of what is
    /// returned is dropped.
    fn partial(&self) -> IoResult<(Partial<'_>, File)> {
        for attempt in 0..100 {
            let name = files::partial_name(attempt);
            match self.0.create(&name) {
                Ok(file) => return Ok((Partial::new(self, name), file)),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
        Err(ErrorKind::AlreadyExists.into())
    }

    /// Gives the finished file its name, the first of `stem.ending`, `stem-2.ending`…
    /// that nothing has, a link included.
    fn name(&self, partial: &Partial<'_>, stem: &str, ending: &str) -> IoResult<String> {
        for n in 1..1000 {
            let name = match n {
                1 => format!("{stem}.{ending}"),
                n => format!("{stem}-{n}.{ending}"),
            };
            match self.0.link(&partial.name, &name) {
                Ok(()) => return Ok(name),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(_) => {}
            }
            // A file system without hard links (FAT, some network shares): the name is
            // taken by a new empty file, and the data moved onto that one.
            match self.0.create(&name) {
                Ok(_) => {}
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
            return match self.0.rename(&partial.name, &name) {
                Ok(()) => Ok(name),
                Err(err) => {
                    let _ = self.0.remove(&name);
                    Err(err)
                }
            };
        }
        Err(ErrorKind::AlreadyExists.into())
    }
}

/// The name of a file before its ending: when it was saved, and something of the
/// message's id, so that the files of two messages are told apart. The id itself can
/// hold anything.
fn stem(time: &str, event_id: &str) -> String {
    let hash = Sha256::digest(event_id.as_bytes());
    let short: String = hash
        .iter()
        .take(5)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{time}-{short}")
}

/// A file that is being written, in the folder's own hidden way of naming one.
struct Partial<'a> {
    folder: &'a Folder,
    name: String,
}

impl<'a> Partial<'a> {
    fn new(folder: &'a Folder, name: String) -> Self {
        // For the end of the program, should it not wait for the disk.
        files::register_partial(&folder.0.path().join(&name));
        Self { folder, name }
    }
}

impl Drop for Partial<'_> {
    fn drop(&mut self) {
        files::unregister_partial(&self.folder.0.path().join(&self.name));
        let _ = self.folder.0.remove(&self.name);
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::super::testing::Dir;
    use super::*;

    static WANTED: AtomicBool = AtomicBool::new(false);

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_file_is_new_private_whole_and_named_by_us() {
        let dir = Dir::new("keep");
        let folder = Folder::open(dir.path()).unwrap();
        let path = folder
            .keep("$../../etc/passwd:evil", "png", b"a picture", &WANTED)
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"a picture");
        assert_eq!(path.parent().unwrap(), dir.path().canonicalize().unwrap());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // Its name says when, and nothing that anyone else chose.
        let name = path.file_name().unwrap().to_str().unwrap();
        let shape: String = name
            .chars()
            .map(|c| if c.is_ascii_hexdigit() { '0' } else { c })
            .collect();
        assert_eq!(shape, "00000000-000000-0000000000.png");
        // Nothing else is there, no part of it either.
        assert_eq!(names(dir.path()), [name]);
    }

    #[test]
    fn nothing_is_overwritten_and_no_link_is_followed() {
        let dir = Dir::new("keep-taken");
        let folder = Folder::open(dir.path()).unwrap();
        let elsewhere = Dir::new("keep-elsewhere");
        let precious = elsewhere.path().join("precious");
        std::fs::write(&precious, b"precious").unwrap();
        std::fs::write(dir.path().join("a.txt"), b"was here").unwrap();
        symlink(&precious, dir.path().join("a-2.txt")).unwrap();
        // One that leads nowhere is not followed to make a file there.
        symlink(elsewhere.path().join("none"), dir.path().join("a-3.txt")).unwrap();
        let write = |file: &mut File| file.write_all(b"new");
        let path = folder.keep_as("a", "txt", &WANTED, write).unwrap();
        assert_eq!(path.file_name().unwrap(), "a-4.txt");
        assert_eq!(
            std::fs::read(dir.path().join("a.txt")).unwrap(),
            b"was here"
        );
        assert_eq!(std::fs::read(&precious).unwrap(), b"precious");
        assert_eq!(names(elsewhere.path()), ["precious"]);
    }

    /// A disk that is full, and a download that nobody waits for any more: nothing
    /// stays, neither under a name nor under a hidden one.
    #[test]
    fn a_file_that_is_not_finished_leaves_nothing() {
        let dir = Dir::new("keep-full");
        let folder = Folder::open(dir.path()).unwrap();
        let full = folder.keep_as("a", "txt", &WANTED, |file| {
            file.write_all(b"half")?;
            Err(ErrorKind::StorageFull.into())
        });
        assert_eq!(full, Err(NotKept::Failed(ErrorKind::StorageFull)));
        assert!(names(dir.path()).is_empty());

        let unwanted = AtomicBool::new(true);
        let dropped = folder.keep("$a", "txt", b"all of it", &unwanted);
        assert_eq!(dropped, Err(NotKept::Unwanted));
        assert!(names(dir.path()).is_empty());
    }

    #[test]
    fn a_folder_that_is_gone_or_replaced_gets_nothing() {
        let base = Dir::new("keep-gone");
        let (here, there) = (base.path().join("here"), base.path().join("there"));
        std::fs::create_dir(&here).unwrap();
        std::fs::create_dir(&there).unwrap();
        // A link at the start is what the user named: it is resolved, once.
        let link = base.path().join("link");
        symlink(&here, &link).unwrap();
        let folder = Folder::open(&link).unwrap();
        std::fs::remove_file(&link).unwrap();
        symlink(&there, &link).unwrap();
        let path = folder.keep("$a", "txt", b"x", &WANTED).unwrap();
        assert_eq!(path.parent().unwrap(), here.canonicalize().unwrap());

        // The folder itself makes way for a link to another one.
        std::fs::remove_dir_all(&here).unwrap();
        symlink(&there, &here).unwrap();
        assert_eq!(folder.keep("$a", "txt", b"x", &WANTED), Err(NotKept::Gone));
        std::fs::remove_file(&here).unwrap();
        assert_eq!(folder.keep("$a", "txt", b"x", &WANTED), Err(NotKept::Gone));
        // Or while the file is being written: what was named by then is taken back.
        let folder = Folder::open(&there).unwrap();
        let moved = base.path().join("moved");
        let result = folder.keep_as("a", "txt", &WANTED, |file| {
            std::fs::rename(&there, &moved)?;
            symlink(base.path(), &there)?;
            file.write_all(b"x")
        });
        assert_eq!(result, Err(NotKept::Gone));
        assert!(names(&moved).is_empty());
        assert_eq!(names(base.path()), ["link", "moved", "there"]);
    }

    #[test]
    fn only_a_folder_that_is_there_is_opened() {
        let dir = Dir::new("keep-open");
        assert!(Folder::open(&dir.path().join("none")).is_err());
        assert!(!dir.path().join("none").exists(), "a folder was made");
        let file = dir.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        let refused = Folder::open(&file).unwrap_err();
        assert!(!refused.contains('/'), "{refused}");
        let everyones = dir.path().join("everyones");
        std::fs::create_dir(&everyones).unwrap();
        let open = |mode| {
            std::fs::set_permissions(&everyones, std::fs::Permissions::from_mode(mode)).unwrap();
            Folder::open(&everyones).is_ok()
        };
        assert!(!open(0o777) && open(0o1777) && open(0o775) && open(0o700));
        let odd = dir.path().join("a\nb");
        std::fs::create_dir(&odd).unwrap();
        assert!(Folder::open(&odd).is_err());
        assert_eq!(format!("{:?}", Folder::open(dir.path()).unwrap()), "Folder");
    }
}
