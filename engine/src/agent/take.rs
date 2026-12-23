//! What a client of the agent socket sends: one plain file, read whole before anything
//! of it is handed on.
//!
//! An agent's file (`mcp --send-dir`) comes from the folders that the user named when
//! the program started, and from nowhere else ([`Folders::take`]). They are opened once
//! (see [`folder`](super::folder)); a path is looked at as a text first, and then opened
//! below the open folder. No link is followed, nothing leads up, and nothing hidden is
//! sent: a name that begins with a dot is where programs keep keys and settings.
//!
//! The file of somebody who types the command ([`file`]) is the one that is named, in
//! whatever folder; all else is the same.
//!
//! A file with more than one hard link counts as being in the folder: nothing about it
//! says which of its names came first.

use std::ffi::OsStr;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read as _};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use super::folder::{self, OpenFolder};
use super::proto::{self, MAX_FILE};

/// The most folders that files are sent from.
const MAX_FOLDERS: usize = 16;
/// The longest path that is looked at, in bytes: what the system takes.
const MAX_PATH: usize = 4096;

/// A file that was read.
#[derive(Clone, PartialEq, Eq)]
pub struct Taken {
    /// The last part of its path, as it may be told (see [`proto::file_name`]).
    pub name: String,
    pub bytes: Vec<u8>,
}

/// Hand-written: what the user's files are called, and what is in them, is private.
impl std::fmt::Debug for Taken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Taken({} bytes)", self.bytes.len())
    }
}

/// Why a file was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotTaken {
    /// The path is none, or too long.
    NoPath,
    /// It is not in one of the folders, by its text.
    Outside,
    /// A part of it is `.` or `..`.
    Steps,
    /// A part of it begins with a dot.
    Hidden,
    /// One of the folders is no longer where it was at the start.
    Gone,
    NotThere,
    /// It is in several of the folders.
    Several,
    /// A part of it is a link (or something else that is no folder).
    Link,
    NotPlain,
    Empty,
    TooLarge,
    /// It was written to while it was read.
    Changed,
    Failed(ErrorKind),
}

impl NotTaken {
    /// What the caller is told. It names no path.
    pub fn message(self) -> String {
        match self {
            Self::NoPath => "that is not a path to a file".to_owned(),
            Self::Outside => "the file is not in a folder that files may be sent from; the \
                              folders were set when this program started"
                .to_owned(),
            Self::Steps => "\".\" and \"..\" are not taken in a path: name the file by its \
                            place in the folder"
                .to_owned(),
            Self::Hidden => {
                "a part of the path begins with a dot; nothing hidden is sent".to_owned()
            }
            Self::Gone => "a folder that files may be sent from was moved, removed or \
                           replaced since this program started"
                .to_owned(),
            Self::NotThere => "there is no such file".to_owned(),
            Self::Several => "there is a file at that path in more than one of the folders: \
                              name it by its whole path"
                .to_owned(),
            Self::Link => "the path leads over a link, or over something that is no folder; \
                           links are not followed"
                .to_owned(),
            Self::NotPlain => "that is not a plain file".to_owned(),
            Self::Empty => "the file is empty".to_owned(),
            Self::TooLarge => format!("the file is larger than {} MiB", MAX_FILE / (1024 * 1024)),
            Self::Changed => "the file was written to while it was read; try again when it \
                              is finished"
                .to_owned(),
            Self::Failed(kind) => format!("could not read the file: {kind}"),
        }
    }
}

impl From<std::io::Error> for NotTaken {
    fn from(err: std::io::Error) -> Self {
        match err.raw_os_error() {
            // Which of the two it is for a link to a folder depends on the system.
            Some(libc::ELOOP | libc::ENOTDIR) => Self::Link,
            Some(libc::ENOENT) => Self::NotThere,
            // What a socket says when it is opened.
            Some(libc::ENXIO) => Self::NotPlain,
            _ => Self::Failed(err.kind()),
        }
    }
}

/// The folders that an agent's files are sent from, as they were found at the start.
pub struct Folders(Vec<OpenFolder>);

/// Hand-written: where they are stays out of logs.
impl std::fmt::Debug for Folders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Folders({})", self.0.len())
    }
}

impl Folders {
    /// Opens each of `dirs`, which all have to be there. The answer for the user names
    /// no path but says what is wrong.
    pub fn open(dirs: &[PathBuf]) -> Result<Self, String> {
        if dirs.len() > MAX_FOLDERS {
            return Err(format!("at most {MAX_FOLDERS} folders can be named"));
        }
        let mut folders: Vec<OpenFolder> = Vec::with_capacity(dirs.len());
        for dir in dirs {
            let folder = OpenFolder::open(dir)?;
            // More likely a slip where another one was meant.
            if folders.iter().any(|known| known.same(&folder)) {
                return Err("the same folder is named twice".to_owned());
            }
            folders.push(folder);
        }
        Ok(Self(folders))
    }

    /// Where they are, for whoever may send from them.
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().map(OpenFolder::path)
    }

    /// Reads the file `path`: one in a folder, or an absolute one that begins with the
    /// path of a folder.
    ///
    /// Waits for the disk: not for a thread that must not.
    pub fn take(&self, path: &str) -> Result<Taken, NotTaken> {
        self.take_while(path, || {})
    }

    /// `meanwhile`: what happens between the first look at the file and its reading.
    fn take_while(&self, path: &str, meanwhile: impl FnOnce()) -> Result<Taken, NotTaken> {
        if path.is_empty() || path.len() > MAX_PATH || path.contains('\0') {
            return Err(NotTaken::NoPath);
        }
        let (parts, file) = if path.starts_with('/') {
            let (folder, rest) = self.holding(path).ok_or(NotTaken::Outside)?;
            let parts = parts(rest)?;
            let file = open_in(folder, &parts)?;
            (parts, file)
        } else {
            let parts = parts(path)?;
            let mut found = None;
            for folder in &self.0 {
                match open_in(folder, &parts) {
                    Err(NotTaken::NotThere) => {}
                    Err(NotTaken::Gone) => return Err(NotTaken::Gone),
                    // Whichever was taken, it could be the wrong one.
                    _ if found.is_some() => return Err(NotTaken::Several),
                    opened => found = Some(opened),
                }
            }
            let file = found.unwrap_or(Err(NotTaken::NotThere))?;
            (parts, file)
        };
        let name = parts.last().copied().unwrap_or_default();
        whole(file, OsStr::new(name), meanwhile)
    }

    /// The folder that `path` lies in by its text, and the rest of the text. If one
    /// folder lies in another, it is the inner one: the user named it for itself.
    fn holding<'a>(&self, path: &'a str) -> Option<(&OpenFolder, &'a str)> {
        self.0
            .iter()
            .filter_map(|folder| {
                // (The root is the one folder whose path ends with a slash.)
                let at = folder.path().to_str()?.trim_end_matches('/');
                let rest = path.strip_prefix(at)?.strip_prefix('/')?;
                Some((folder, rest))
            })
            .min_by_key(|(_, rest)| rest.len())
    }
}

/// The names that `path`, the text of a path in a folder, is made of.
fn parts(path: &str) -> Result<Vec<&str>, NotTaken> {
    // A slash at the end means a folder.
    if path.is_empty() || path.ends_with('/') {
        return Err(NotTaken::NotPlain);
    }
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    for part in &parts {
        match *part {
            "." | ".." => return Err(NotTaken::Steps),
            part if part.starts_with('.') => return Err(NotTaken::Hidden),
            _ => {}
        }
    }
    Ok(parts)
}

fn open_in(folder: &OpenFolder, parts: &[&str]) -> Result<File, NotTaken> {
    // What is opened lies in the folder that was there at the start either way. But its
    // path means something else now, and so does the path the caller gave.
    if !folder.in_place() {
        return Err(NotTaken::Gone);
    }
    let parts: Vec<&OsStr> = parts.iter().map(OsStr::new).collect();
    Ok(folder.read(&parts)?)
}

/// Reads the file `path` of somebody who names it on the command line: it can be in any
/// folder, and the way there is theirs to choose. It is no link itself, so that it is
/// what it is called, and no name in the path is a hidden one.
///
/// Waits for the disk: not for a thread that must not.
pub fn file(path: &Path) -> Result<Taken, NotTaken> {
    let hidden = |part: Component<'_>| matches!(part, Component::Normal(name) if name.as_bytes().starts_with(b"."));
    if path.components().any(hidden) {
        return Err(NotTaken::Hidden);
    }
    let name = path.file_name().ok_or(NotTaken::NotPlain)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(folder::READ)
        .open(path)?;
    whole(file, name, || {})
}

/// What tells that a file was written to.
fn state(about: &Metadata) -> (u64, i64, i64) {
    (about.len(), about.mtime(), about.mtime_nsec())
}

/// Reads `file`, which is called `name`: a plain one, of a size that is taken, and the
/// same at the end as at the start. All that is asked is asked of the open file.
fn whole(file: File, name: &OsStr, meanwhile: impl FnOnce()) -> Result<Taken, NotTaken> {
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(NotTaken::NotPlain);
    }
    if before.len() > MAX_FILE as u64 {
        return Err(NotTaken::TooLarge);
    }
    meanwhile();
    let mut bytes = Vec::new();
    // One byte more than is taken: a file that grew is told from one that fits.
    (&file).take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE {
        return Err(NotTaken::TooLarge);
    }
    if bytes.len() as u64 != before.len() || state(&file.metadata()?) != state(&before) {
        return Err(NotTaken::Changed);
    }
    if bytes.is_empty() {
        return Err(NotTaken::Empty);
    }
    Ok(Taken {
        name: proto::file_name(&name.to_string_lossy()),
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::os::unix::fs::symlink;
    use std::time::Duration;

    use super::super::testing::Dir;
    use super::*;

    fn folders(dirs: &[&Path]) -> Folders {
        let dirs: Vec<PathBuf> = dirs.iter().map(|dir| dir.to_path_buf()).collect();
        Folders::open(&dirs).unwrap()
    }

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn pipe(path: &Path) {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: a string that ends.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }

    /// `work` on a thread of its own: a test must fail, not hang, when it waits.
    fn in_time<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (done, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(work()));
        told.recv_timeout(Duration::from_secs(10))
            .expect("it is not waited for")
    }

    #[test]
    fn a_file_is_taken_by_its_place_in_the_folder_or_by_its_whole_path() {
        let dir = Dir::new("take");
        put(&dir.path().join("a.txt"), b"one");
        put(&dir.path().join("deep/er/b c.txt"), b"two");
        let folders = folders(&[dir.path()]);
        let real = dir.path().canonicalize().unwrap();
        let real = real.to_str().unwrap();
        for (path, name, bytes) in [
            ("a.txt".to_owned(), "a.txt", &b"one"[..]),
            ("deep/er/b c.txt".to_owned(), "b c.txt", b"two"),
            ("deep//er/b c.txt".to_owned(), "b c.txt", b"two"),
            (format!("{real}/a.txt"), "a.txt", b"one"),
            (format!("{real}/deep/er/b c.txt"), "b c.txt", b"two"),
        ] {
            let taken = folders.take(&path).unwrap();
            assert_eq!((taken.name.as_str(), &*taken.bytes), (name, bytes));
        }
        for path in ["none.txt", "deep/none.txt", "none/a.txt"] {
            assert_eq!(folders.take(path), Err(NotTaken::NotThere), "{path}");
        }
        for path in ["deep", "deep/", "deep/er", ""] {
            let refused = folders.take(path).unwrap_err();
            assert!(
                matches!(refused, NotTaken::NotPlain | NotTaken::NoPath),
                "{path}: {refused:?}"
            );
        }
        assert_eq!(folders.take("a.txt/b"), Err(NotTaken::Link));
        assert_eq!(folders.take("a\0.txt"), Err(NotTaken::NoPath));
        assert_eq!(folders.take(&"a/".repeat(4000)), Err(NotTaken::NoPath));
    }

    #[test]
    fn nothing_outside_the_folder_is_reached() {
        let base = Dir::new("take-out");
        let folder = base.path().join("out");
        put(&folder.join("a.txt"), b"fine");
        put(&folder.join("in/a.txt"), b"fine");
        put(&base.path().join("secret"), b"secret");
        put(&base.path().join("out-of-it/a.txt"), b"secret");
        let folders = folders(&[&folder]);
        let real = folder.canonicalize().unwrap();
        let (real, up) = (
            real.to_str().unwrap(),
            real.parent().unwrap().to_str().unwrap(),
        );
        for path in [
            "../secret".to_owned(),
            "in/../../secret".to_owned(),
            "in/../a.txt".to_owned(),
            "./a.txt".to_owned(),
            "..".to_owned(),
            format!("{real}/../secret"),
            format!("{real}/./a.txt"),
        ] {
            assert_eq!(folders.take(&path), Err(NotTaken::Steps), "{path}");
        }
        for path in [
            format!("{up}/secret"),
            // Begins with the same letters, and is another folder.
            format!("{up}/out-of-it/a.txt"),
            real.to_owned(),
            format!("/{real}/a.txt"),
            "/etc/passwd".to_owned(),
            "/".to_owned(),
        ] {
            assert_eq!(folders.take(&path), Err(NotTaken::Outside), "{path}");
        }
    }

    #[test]
    fn nothing_hidden_is_taken() {
        let dir = Dir::new("take-hidden");
        put(&dir.path().join(".env"), b"KEY=1");
        put(&dir.path().join(".git/config"), b"token");
        put(&dir.path().join("in/.ssh/id"), b"key");
        put(&dir.path().join("...odd"), b"odd");
        let real = dir.path().canonicalize().unwrap();
        let of_it = folders(&[dir.path()]);
        for path in [".env", ".git/config", "in/.ssh/id", "...odd"] {
            assert_eq!(of_it.take(path), Err(NotTaken::Hidden), "{path}");
            let whole = format!("{}/{path}", real.display());
            assert_eq!(of_it.take(&whole), Err(NotTaken::Hidden), "{whole}");
            let typed = file(&dir.path().join(path));
            assert_eq!(typed, Err(NotTaken::Hidden), "{path}");
        }
        // A hidden folder that the user named is the user's word, for that one folder.
        let inner = folders(&[dir.path(), &dir.path().join(".git")]);
        let whole = format!("{}/.git/config", real.display());
        assert_eq!(inner.take(&whole).unwrap().bytes, b"token");
        assert_eq!(inner.take("config").unwrap().bytes, b"token");
        assert_eq!(inner.take(".git/config"), Err(NotTaken::Hidden));
        assert_eq!(inner.take(".env"), Err(NotTaken::Hidden));
    }

    #[test]
    fn no_link_is_followed_as_the_file_or_on_the_way() {
        let base = Dir::new("take-link");
        let folder = base.path().join("out");
        put(&folder.join("in/a.txt"), b"fine");
        put(&base.path().join("secret/a.txt"), b"secret");
        symlink(base.path().join("secret/a.txt"), folder.join("file.txt")).unwrap();
        symlink(base.path().join("secret"), folder.join("way")).unwrap();
        // Not one that stays in the folder either.
        symlink("in/a.txt", folder.join("near.txt")).unwrap();
        symlink("in", folder.join("beside")).unwrap();
        symlink("nowhere", folder.join("lost.txt")).unwrap();
        let of_it = folders(&[&folder]);
        for path in [
            "file.txt",
            "way/a.txt",
            "near.txt",
            "beside/a.txt",
            "lost.txt",
        ] {
            assert_eq!(of_it.take(path), Err(NotTaken::Link), "{path}");
        }
        assert_eq!(
            file(&folder.join("file.txt")),
            Err(NotTaken::Link),
            "a link on the command line"
        );
        // The way there is up to who types it: a home can be reached over a link.
        assert_eq!(file(&folder.join("beside/a.txt")).unwrap().bytes, b"fine");
        // A folder that was one at the start and makes way for a link.
        assert_eq!(of_it.take("in/a.txt").unwrap().bytes, b"fine");
        std::fs::rename(folder.join("in"), folder.join("was")).unwrap();
        symlink(base.path().join("secret"), folder.join("in")).unwrap();
        assert_eq!(of_it.take("in/a.txt"), Err(NotTaken::Link));
    }

    #[test]
    fn a_folder_that_is_gone_or_replaced_gives_nothing() {
        let base = Dir::new("take-gone");
        let (here, there) = (base.path().join("here"), base.path().join("there"));
        put(&here.join("a.txt"), b"here");
        put(&there.join("a.txt"), b"there");
        let of_it = folders(&[&here]);
        let real = here.canonicalize().unwrap();
        let whole = format!("{}/a.txt", real.display());
        assert_eq!(of_it.take(&whole).unwrap().bytes, b"here");
        std::fs::rename(&here, base.path().join("moved")).unwrap();
        for path in ["a.txt", &whole] {
            assert_eq!(of_it.take(path), Err(NotTaken::Gone), "{path}");
        }
        symlink(&there, &here).unwrap();
        for path in ["a.txt", &whole] {
            assert_eq!(of_it.take(path), Err(NotTaken::Gone), "{path}");
        }
    }

    #[test]
    fn a_path_that_fits_several_folders_is_nobodys() {
        let base = Dir::new("take-several");
        let (one, two) = (base.path().join("one"), base.path().join("two"));
        put(&one.join("both.txt"), b"1");
        put(&two.join("both.txt"), b"2");
        put(&two.join("two.txt"), b"2");
        put(&one.join("odd.txt"), b"1");
        symlink(one.join("odd.txt"), two.join("odd.txt")).unwrap();
        let of_both = folders(&[&one, &two]);
        assert_eq!(of_both.take("both.txt"), Err(NotTaken::Several));
        assert_eq!(of_both.take("odd.txt"), Err(NotTaken::Several));
        assert_eq!(of_both.take("two.txt").unwrap().bytes, b"2");
        let whole = format!("{}/both.txt", two.canonicalize().unwrap().display());
        assert_eq!(of_both.take(&whole).unwrap().bytes, b"2");
    }

    #[test]
    fn a_pipe_a_socket_and_a_device_are_refused_and_not_waited_for() {
        let dir = Dir::new("take-pipe");
        let path = dir.path().to_owned();
        pipe(&path.join("pipe"));
        let _socket = std::os::unix::net::UnixListener::bind(path.join("socket")).unwrap();
        for name in ["pipe", "socket"] {
            let of_it = folders(&[&path]);
            let refused = in_time(move || of_it.take(name));
            assert_eq!(refused, Err(NotTaken::NotPlain), "{name}");
            let typed = path.join(name);
            assert_eq!(in_time(move || file(&typed)), Err(NotTaken::NotPlain));
        }
        let endless = in_time(|| file(Path::new("/dev/zero")));
        assert_eq!(endless, Err(NotTaken::NotPlain));
    }

    #[test]
    fn a_file_is_taken_up_to_its_largest_size_and_not_a_byte_more() {
        let dir = Dir::new("take-large");
        let path = dir.path().join("a.bin");
        let of_it = folders(&[dir.path()]);
        let sized = |size: usize| File::create(&path).unwrap().set_len(size as u64).unwrap();
        sized(MAX_FILE);
        assert_eq!(of_it.take("a.bin").unwrap().bytes.len(), MAX_FILE);
        sized(MAX_FILE + 1);
        assert_eq!(of_it.take("a.bin"), Err(NotTaken::TooLarge));
        assert_eq!(file(&path), Err(NotTaken::TooLarge));
        sized(0);
        assert_eq!(of_it.take("a.bin"), Err(NotTaken::Empty));
    }

    #[test]
    fn a_file_that_changes_while_it_is_read_is_refused() {
        let dir = Dir::new("take-grows");
        let path = dir.path().join("a.log");
        let of_it = folders(&[dir.path()]);
        put(&path, b"one line\n");
        let write_more = |bytes: &[u8]| {
            let mut file = OpenOptions::new().append(true).open(&path).unwrap();
            file.write_all(bytes).unwrap();
        };
        let grown = of_it.take_while("a.log", || write_more(b"another\n"));
        assert_eq!(grown, Err(NotTaken::Changed));
        // It is read to the most that is taken, however much there is by then.
        let grown = of_it.take_while("a.log", || {
            let file = OpenOptions::new().write(true).open(&path).unwrap();
            file.set_len(4 * MAX_FILE as u64).unwrap();
        });
        assert_eq!(grown, Err(NotTaken::TooLarge));
        put(&path, b"one line\n");
        let cut = of_it.take_while("a.log", || {
            let file = OpenOptions::new().write(true).open(&path).unwrap();
            file.set_len(3).unwrap();
        });
        assert_eq!(cut, Err(NotTaken::Changed));
        // The name leads to another file by then: the one that was opened is read.
        put(&path, b"one line\n");
        let swapped = of_it.take_while("a.log", || {
            std::fs::rename(&path, dir.path().join("b.log")).unwrap();
            put(&path, b"something else\n");
        });
        assert_eq!(swapped.unwrap().bytes, b"one line\n");
    }

    /// The way that is taken where the system has no call for all of it.
    #[test]
    fn part_by_part_the_same_is_reached_and_the_same_is_not() {
        let base = Dir::new("take-parts");
        let folder = base.path().join("out");
        put(&folder.join("in/deep/a.txt"), b"fine");
        put(&base.path().join("secret/a.txt"), b"secret");
        symlink(base.path().join("secret"), folder.join("way")).unwrap();
        symlink(base.path().join("secret/a.txt"), folder.join("file.txt")).unwrap();
        pipe(&folder.join("pipe"));
        let open = OpenFolder::open(&folder).unwrap();
        let by_parts = |parts: &[&str]| {
            let parts: Vec<&OsStr> = parts.iter().map(OsStr::new).collect();
            open.read_part_by_part(&parts).map_err(NotTaken::from)
        };
        let file = by_parts(&["in", "deep", "a.txt"]).unwrap();
        let taken = whole(file, OsStr::new("a.txt"), || {}).unwrap();
        assert_eq!(taken.bytes, b"fine");
        assert_eq!(by_parts(&["way", "a.txt"]).unwrap_err(), NotTaken::Link);
        assert_eq!(by_parts(&["file.txt"]).unwrap_err(), NotTaken::Link);
        assert_eq!(by_parts(&["in", "none"]).unwrap_err(), NotTaken::NotThere);
        let pipe = by_parts(&["pipe"]).unwrap();
        assert_eq!(
            whole(pipe, OsStr::new("pipe"), || {}),
            Err(NotTaken::NotPlain)
        );
        // Neither way takes more than one name for a part, or a step.
        for parts in [&["in/deep", "a.txt"][..], &["..", "secret"], &[""], &[]] {
            let parts: Vec<&OsStr> = parts.iter().map(OsStr::new).collect();
            for opened in [open.read(&parts), open.read_part_by_part(&parts)] {
                assert_eq!(opened.unwrap_err().kind(), ErrorKind::InvalidInput);
            }
        }
    }

    #[test]
    fn the_folders_have_to_be_there_each_once_and_not_too_many() {
        let base = Dir::new("take-open");
        let dir = |name: &str| {
            let dir = base.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        };
        let one = dir("one");
        assert!(Folders::open(&[one.clone(), dir("two")]).is_ok());
        for wrong in [
            vec![base.path().join("none")],
            vec![one.clone(), base.path().join("none")],
            vec![one.clone(), one.clone()],
            vec![one.clone(), base.path().join("two/../one")],
            (0..=MAX_FOLDERS).map(|n| dir(&n.to_string())).collect(),
        ] {
            let refused = Folders::open(&wrong).unwrap_err();
            assert!(!refused.contains('/'), "{refused}");
        }
    }

    #[test]
    fn a_name_is_told_without_what_a_terminal_would_act_on() {
        let dir = Dir::new("take-name");
        put(&dir.path().join("a\u{1b}[31m\nb.txt"), b"x");
        let taken = folders(&[dir.path()]).take("a\u{1b}[31m\nb.txt").unwrap();
        assert_eq!(taken.name, "a[31m b.txt");
        assert_eq!(format!("{taken:?}"), "Taken(1 bytes)");
        assert_eq!(format!("{:?}", folders(&[dir.path()])), "Folders(1)");
        for why in [
            NotTaken::NoPath,
            NotTaken::Outside,
            NotTaken::Steps,
            NotTaken::Hidden,
            NotTaken::Gone,
            NotTaken::NotThere,
            NotTaken::Several,
            NotTaken::Link,
            NotTaken::NotPlain,
            NotTaken::Empty,
            NotTaken::TooLarge,
            NotTaken::Changed,
            NotTaken::Failed(ErrorKind::PermissionDenied),
        ] {
            assert!(!why.message().contains('/'), "{why:?}");
        }
    }
}
