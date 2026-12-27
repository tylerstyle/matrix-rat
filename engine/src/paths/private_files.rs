//! Files and folders of this user's alone, in a folder other programs can reach (the
//! runtime folder, the system's temporary one): the check of the folder, a new file or
//! folder in it that is nobody else's, and the sweep of what a killed run left there.
//! Sounds, pasted pictures, the editor's drafts, converted videos and the icons of
//! notifications all go through here, so what is refused for one is refused for all.

use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// How many names are tried for something new before giving up.
const TRIES: u32 = 8;

/// Makes `dir` if it is not there, owner-only, and checks that it is a folder of this
/// user's (not a link to one elsewhere). A folder that is not is refused with an error
/// of the kind `Other`. One that is open to others is closed. (The agent socket's folder
/// is checked with this too.)
pub fn private_dir(dir: &Path) -> io::Result<()> {
    private_dir_of(dir, this_user())
}

fn private_dir_of(dir: &Path, user: libc::uid_t) -> io::Result<()> {
    let meta = match own_folder(dir, user) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => make_own_folder(dir, user)?,
        looked => looked?,
    };
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Makes `dir`, owner-only, and looks at it: somebody else may have put something there just
/// before, and what is no folder of `user`'s is refused as [`own_folder`] does it.
fn make_own_folder(dir: &Path, user: libc::uid_t) -> io::Result<Metadata> {
    match DirBuilder::new().recursive(true).mode(0o700).create(dir) {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => Err(err),
        _ => own_folder(dir, user),
    }
}

/// Whether `dir` is a folder of this user's, and no link to one: what is cleared away in
/// a folder is cleared only there.
pub fn is_own_folder(dir: &Path) -> bool {
    own_folder(dir, this_user()).is_ok()
}

fn this_user() -> libc::uid_t {
    // SAFETY: a plain system call without arguments.
    unsafe { libc::geteuid() }
}

/// What `dir` is, if it is a folder and `user`'s: a link to one is neither.
fn own_folder(dir: &Path, user: libc::uid_t) -> io::Result<Metadata> {
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_dir() && meta.uid() == user {
        Ok(meta)
    } else {
        Err(io::Error::other("not a private folder"))
    }
}

/// The new file `path`, empty, owner-only and open for writing. It is an error of the
/// kind `AlreadyExists` if anything has that name: a link someone else put there is
/// never followed.
pub fn create_new(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// A new file (see [`create_new`]) under the first name of `name` that is free.
pub fn new_file(name: impl FnMut(u32) -> PathBuf) -> io::Result<(PathBuf, File)> {
    first_free(name, create_new)
}

/// A new folder, owner-only, under the first name of `name` that is free.
pub fn new_folder(name: impl FnMut(u32) -> PathBuf) -> io::Result<PathBuf> {
    // Fails if anything is already there, so it is ours and private from the start.
    first_free(name, |path| DirBuilder::new().mode(0o700).create(path)).map(|(path, ())| path)
}

/// What `make` makes at the first path of `name` (asked with the number of the try, from
/// 0) that has nothing yet, and that path. `make` must fail with the kind `AlreadyExists`
/// rather than touch what is there. After [`TRIES`] tries its last error is the answer.
pub fn first_free<T>(
    mut name: impl FnMut(u32) -> PathBuf,
    mut make: impl FnMut(&Path) -> io::Result<T>,
) -> io::Result<(PathBuf, T)> {
    let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
    for attempt in 0..TRIES {
        let path = name(attempt);
        match make(&path) {
            Ok(made) => return Ok((path, made)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => last = err,
            Err(err) => return Err(err),
        }
    }
    Err(last)
}

/// Sixteen random hex digits, from the system's random source (or, should it not be
/// there, from the standard library's randomly seeded hasher).
pub fn random_hex() -> String {
    let mut bytes = [0u8; 8];
    let random = File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map(|()| u64::from_ne_bytes(bytes))
        .unwrap_or_else(|_| {
            use std::hash::BuildHasher;
            let nanos = crate::time::SystemTime::now()
                .duration_since(crate::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos());
            std::hash::RandomState::new().hash_one((nanos, std::process::id()))
        });
    format!("{random:016x}")
}

/// What an earlier run may have left behind.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Leftover {
    /// Files, sockets and links (the link goes, not what it leads to): a folder of such a
    /// name is not ours.
    Files,
    /// Folders, with all that is in them: a file or a link of such a name is not ours.
    Folders,
}

/// Removes what an earlier run left in `dir` (it was killed, or ended while something was
/// still to be done with it): what is of the kind `what` and has a name that starts with
/// one of `ours`. A folder that is not there is fine; one that is not this user's own, or
/// a link, is left alone.
pub fn remove_leftovers(dir: &Path, what: Leftover, ours: &[&str]) {
    remove_leftovers_of(dir, what, ours, this_user());
}

fn remove_leftovers_of(dir: &Path, what: Leftover, ours: &[&str], user: libc::uid_t) {
    if own_folder(dir, user).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // The kind of the entry itself: a link is no folder.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !ours.iter().any(|start| name.starts_with(start))
            || kind.is_dir() != (what == Leftover::Folders)
        {
            continue;
        }
        let _ = match what {
            Leftover::Files => fs::remove_file(entry.path()),
            // Follows no link inside.
            Leftover::Folders => fs::remove_dir_all(entry.path()),
        };
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::notify::tests::TempDir;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_private_folder_is_the_owners_only_and_no_link_or_strangers_folder_is_one() {
        let root = TempDir::new("private-dir");
        let dir = root.0.join("new").join("deep");
        private_dir(&dir).unwrap();
        assert_eq!((mode(&dir), mode(dir.parent().unwrap())), (0o700, 0o700));
        // One that is open to others is closed.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);

        let refused =
            |done: io::Result<()>| assert_eq!(done.unwrap_err().kind(), io::ErrorKind::Other);
        let link = root.0.join("link");
        symlink(&dir, &link).unwrap();
        refused(private_dir(&link));
        let nowhere = root.0.join("nowhere");
        symlink(root.0.join("missing"), &nowhere).unwrap();
        refused(private_dir(&nowhere));
        let file = root.0.join("file");
        fs::write(&file, b"x").unwrap();
        refused(private_dir(&file));
        // A folder of somebody else's is not taken, nor are its permissions changed. (To
        // the check this user is the other one: a test cannot give a folder away.)
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        refused(private_dir_of(&dir, this_user().wrapping_add(1)));
        assert_eq!(mode(&dir), 0o755);
    }

    /// What comes to the folder's place between the look and the making of it.
    #[test]
    fn what_takes_the_place_of_a_new_private_folder_is_refused_as_what_was_there_is() {
        let root = TempDir::new("private-between");
        let file = root.0.join("file");
        fs::write(&file, b"x").unwrap();
        let link = root.0.join("link");
        symlink(root.0.join("missing"), &link).unwrap();
        for taken in [&file, &link] {
            let refused = make_own_folder(taken, this_user()).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::Other, "{refused}");
        }
        // One of this user's own is taken, and one open to others closed.
        let dir = root.0.join("dir");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let open = make_own_folder(&dir, this_user()).unwrap();
        assert_eq!(open.mode() & 0o777, 0o755);
        private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        // What keeps it from being made is told as it is.
        let under_a_file = make_own_folder(&file.join("dir"), this_user()).unwrap_err();
        assert_eq!(under_a_file.kind(), io::ErrorKind::NotADirectory);
    }

    #[test]
    fn a_new_file_or_folder_is_private_and_never_one_that_is_there() {
        let root = TempDir::new("private-new");
        let theirs = root.0.join("theirs");
        fs::write(&theirs, b"theirs").unwrap();
        // The first names are taken: by a file, by a folder and by a link, which would
        // lead to a file of theirs.
        fs::write(root.0.join("new-0"), b"there").unwrap();
        fs::create_dir(root.0.join("new-1")).unwrap();
        symlink(&theirs, root.0.join("new-2")).unwrap();
        let name = |attempt| root.0.join(format!("new-{attempt}"));

        let (path, mut file) = new_file(name).unwrap();
        assert_eq!(path, root.0.join("new-3"));
        io::Write::write_all(&mut file, b"ours").unwrap();
        assert_eq!(mode(&path), 0o600);
        let folder = new_folder(name).unwrap();
        assert_eq!(folder, root.0.join("new-4"));
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(fs::read(&theirs).unwrap(), b"theirs");
        assert_eq!(fs::read(root.0.join("new-0")).unwrap(), b"there");

        // Eight names and no more; another error than a taken name ends it at once.
        let mut asked = Vec::new();
        let taken = new_file(|attempt| {
            asked.push(attempt);
            theirs.clone()
        });
        assert_eq!(taken.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(asked, [0, 1, 2, 3, 4, 5, 6, 7]);
        let mut asked = 0;
        let missing = new_folder(|_| {
            asked += 1;
            root.0.join("missing").join("new")
        });
        assert_eq!(missing.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(asked, 1);
    }

    #[test]
    fn leftovers_go_by_name_and_kind_and_only_from_a_folder_of_ones_own() {
        let root = TempDir::new("private-sweep");
        let elsewhere = root.0.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("kept"), b"x").unwrap();
        let dir = root.0.join("dir");
        let fill = || {
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("a-file"), b"x").unwrap();
            fs::write(dir.join("b-file"), b"x").unwrap();
            fs::write(dir.join("other"), b"x").unwrap();
            fs::create_dir(dir.join("a-dir")).unwrap();
            symlink(&elsewhere, dir.join("a-dir").join("inside")).unwrap();
            symlink(&elsewhere, dir.join("a-link")).unwrap();
        };
        let all = ["a-dir", "a-file", "a-link", "b-file", "other"];

        // Not through a link to the folder, and not in somebody else's.
        fill();
        let link = root.0.join("link");
        symlink(&dir, &link).unwrap();
        for what in [Leftover::Files, Leftover::Folders] {
            remove_leftovers(&link, what, &["a-", "b-"]);
            remove_leftovers_of(&dir, what, &["a-", "b-"], this_user().wrapping_add(1));
        }
        assert_eq!(names(&dir), all);

        remove_leftovers(&dir, Leftover::Files, &["a-", "b-"]);
        assert_eq!(names(&dir), ["a-dir", "other"]);
        fill();
        remove_leftovers(&dir, Leftover::Folders, &["a-"]);
        assert_eq!(names(&dir), ["a-file", "a-link", "b-file", "other"]);
        // What the links lead to is as it was.
        assert_eq!(names(&elsewhere), ["kept"]);
        // A folder that is not there yet is fine.
        remove_leftovers(&root.0.join("missing"), Leftover::Files, &["a-"]);
    }
}
