//! Running the editor on this machine: the command from `$VISUAL` and `$EDITOR`, the
//! owner-only temporary file it edits, and the program itself.
//!
//! The file lies in a folder of its own, made for this one edit: editors put swap and
//! backup files next to the file they edit, and these hold the draft too. The folder
//! goes with all in it when the edit is over, and what a killed run left is swept
//! ([`remove_leftovers`]).

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};

use super::{Failure, Outcome, Request, decide};

/// The most of what the editor left that is read: far more than a message can hold
/// (a homeserver takes 64 KiB for a whole event), and so little that a file grown huge
/// by mistake is not read into memory. More is not taken.
pub const MAX_TEXT: u64 = 1024 * 1024;
/// How the folders of an edit start, in the profile's folder.
const COMPOSE: &str = "compose-";
/// How they start in the system's temporary folder, shared with others.
const FALLBACK: &str = "matrix-rat-compose-";
/// How the files kept for the user (too long to take) start, in the profile's folder
/// for them.
const KEPT_FILE: &str = "edit-";
/// What the folders of an edit whose file was too long to read are named instead, in
/// the same place, when the file could not be moved to the profile: kept for the
/// user, never swept.
const KEPT: &str = "kept-";
/// The same in the system's temporary folder.
const FALLBACK_KEPT: &str = "matrix-rat-kept-";
/// The file's name in its folder; `.md`, so that editors pick Markdown highlighting.
const FILE_NAME: &str = "message.md";

/// The editor command from the two variables: `$VISUAL` if it is set to something,
/// else `$EDITOR`, split into words like a shell would (`code --wait`,
/// `emacsclient -t`, `'my editor' -f`). No guess when neither is set.
pub fn command(visual: Option<&str>, editor: Option<&str>) -> Result<Vec<String>, Failure> {
    let chosen = [visual, editor]
        .into_iter()
        .flatten()
        .find(|value| !value.trim().is_empty())
        .ok_or(Failure::NotSet)?;
    match shlex::split(chosen) {
        Some(words) if !words.is_empty() => Ok(words),
        Some(_) => Err(Failure::NotSet),
        None => Err(Failure::BadCommand),
    }
}

/// [`command`] for the process's own environment.
pub fn command_from_env() -> Result<Vec<String>, Failure> {
    let var = |name| std::env::var_os(name).and_then(|value| value.into_string().ok());
    command(var("VISUAL").as_deref(), var("EDITOR").as_deref())
}

/// A file holding the draft while the editor has it: owner-only, ending in `.md` (so
/// that editors pick Markdown highlighting), in an owner-only folder of its own, and
/// gone with that folder and all else in it when this is dropped.
pub struct TempFile {
    path: PathBuf,
    /// The folder made only for this file.
    own_dir: PathBuf,
    /// Kept for the user ([`TempFile::keep`]): not removed.
    kept: bool,
}

/// Hand-written: a path names the user's home or temporary directory.
impl fmt::Debug for TempFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TempFile")
    }
}

impl TempFile {
    /// Creates a new file holding `text` in a folder of its own inside `dir` (made if
    /// need be, owner-only; refused if it is a link or another's, see
    /// `audio::private_dir`). A directory that cannot be used is replaced by the
    /// system's temporary directory, where the folder of its own matters all the more.
    pub fn create(dir: &Path, text: &str) -> io::Result<Self> {
        crate::audio::private_dir(dir)
            .and_then(|()| Self::create_in(dir, COMPOSE, text))
            .or_else(|_| Self::create_in(&std::env::temp_dir(), FALLBACK, text))
    }

    fn create_in(parent: &Path, prefix: &str, text: &str) -> io::Result<Self> {
        let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
        for _ in 0..8 {
            let own_dir = parent.join(format!("{prefix}{}", crate::audio::random_hex()));
            // Fails if anything is already there, so it is ours and private from the start.
            match fs::DirBuilder::new().mode(0o700).create(&own_dir) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    last = err;
                    continue;
                }
                Err(err) => return Err(err),
            }
            // Removed by `Drop` also if writing fails.
            let temp = Self {
                path: own_dir.join(FILE_NAME),
                own_dir,
                kept: false,
            };
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp.path)?
                .write_all(text.as_bytes())?;
            return Ok(temp);
        }
        Err(last)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Keeps the file for the user: moved into `keep_in`, where nothing of the app
    /// removes it, or else left where it is; see [`Kept`].
    fn keep(mut self, keep_in: &Path) -> Kept {
        match move_into(&self.path, keep_in) {
            // Its folder goes as usual, with what else the editor left in it.
            Ok(file) => Kept::Moved(file),
            Err(_) => {
                self.kept = true;
                Kept::LeftAt(self.rename_in_place())
            }
        }
    }

    /// Renames the file's folder in its place so that no sweep takes it (owner-only, as
    /// it was), and returns it. One that cannot be renamed stays as it is, all the same.
    fn rename_in_place(&self) -> PathBuf {
        let name = self
            .own_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let renamed = name.as_deref().and_then(|name| {
            let (prefix, kept) = if name.starts_with(FALLBACK) {
                (FALLBACK, FALLBACK_KEPT)
            } else {
                (COMPOSE, KEPT)
            };
            let rest = name.strip_prefix(prefix)?;
            let to = self.own_dir.with_file_name(format!("{kept}{rest}"));
            fs::rename(&self.own_dir, &to).ok().map(|()| to)
        });
        renamed.unwrap_or_else(|| self.own_dir.clone())
    }
}

/// Where a file too long to take was kept.
pub enum Kept {
    /// The file, in the profile's folder for kept edits.
    Moved(PathBuf),
    /// The folder the editor had it in: it could not be moved, and the system may clear
    /// that folder (at logout, or at a restart).
    LeftAt(PathBuf),
}

/// Hand-written: no path in `Debug` output.
impl fmt::Debug for Kept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kept::Moved(_) => "Kept::Moved",
            Kept::LeftAt(_) => "Kept::LeftAt",
        })
    }
}

/// Puts the file `from` into the folder `to` (made, owner-only, if it is not there)
/// under a name of its own, owner-only, and returns where it is now. In one file
/// system it is linked there; across two (the runtime folder is often in memory) it is
/// copied and written through to the disk. `from` itself is left: it goes with its
/// folder once this succeeded. If anything fails, nothing half-written stays in `to`.
fn move_into(from: &Path, to: &Path) -> io::Result<PathBuf> {
    // A link the editor left is not followed.
    if !fs::symlink_metadata(from)?.file_type().is_file() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    crate::audio::private_dir(to)?;
    let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
    for _ in 0..8 {
        let target = to.join(format!("{KEPT_FILE}{}.md", crate::audio::random_hex()));
        // Neither ever replaces a file that is there.
        let placed = match fs::hard_link(from, &target) {
            Ok(()) => {
                // The editor may have written the file anew, with other permissions.
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o600));
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(err),
            // Another file system, or one without links.
            Err(_) => copy_into(from, &target),
        };
        match placed {
            Ok(()) => {
                // The new name too is on the disk before the old one goes.
                let _ = File::open(to).and_then(|dir| dir.sync_all());
                return Ok(target);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => last = err,
            Err(err) => return Err(err),
        }
    }
    Err(last)
}

/// Copies `from` into the new file `target` (owner-only; never one that is there) and
/// writes it through to the disk. If that fails, the copy is removed.
fn copy_into(from: &Path, target: &Path) -> io::Result<()> {
    let mut source = File::open(from)?;
    let mut copy = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(target)?;
    let copied = io::copy(&mut source, &mut copy).and_then(|_| copy.sync_all());
    if copied.is_err() {
        drop(copy);
        let _ = fs::remove_file(target);
    }
    copied
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.kept {
            return;
        }
        // With what the editor left beside the file: its swap and backup files.
        let _ = fs::remove_dir_all(&self.own_dir);
    }
}

/// Removes the folders of edits that an earlier run left in `dir` (it was killed while
/// the editor was open), by our own names only. A folder that is not there is fine; a
/// link is not followed.
pub fn remove_leftovers(dir: &Path) {
    if !fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(COMPOSE);
        // `file_type` does not follow a link, and `remove_dir_all` follows none inside.
        if ours && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Reads the file at `path`, but no more than `max` bytes: a longer one is an error.
fn read_at_most(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(max.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::from(io::ErrorKind::FileTooLarge));
    }
    Ok(bytes)
}

/// The editor while it runs, so that a signal the app gets meanwhile (`SIGTERM`,
/// `SIGHUP`) can be passed on to it. Clones share it.
#[derive(Clone, Default)]
pub struct Editor {
    running: Arc<Mutex<State>>,
}

#[derive(Clone, Copy, Default)]
enum State {
    /// Not started yet.
    #[default]
    Starting,
    /// Its process, from its start until it has ended and is about to be waited for:
    /// while it is here, its number is its own.
    Running(libc::pid_t),
    /// Ended, or could not be started, or cannot be sent signals (see
    /// [`wait_without_reaping`]).
    Ended,
}

/// What became of a signal for the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// It was sent.
    Yes,
    /// The editor is not running yet: it may be a moment later.
    NotYet,
    /// The editor will not be running any more (or cannot be sent signals).
    Never,
}

/// Hand-written: no process number in `Debug` output.
impl fmt::Debug for Editor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Editor")
    }
}

impl Editor {
    fn running(&self) -> std::sync::MutexGuard<'_, State> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends `signal` to the editor if it runs.
    pub fn signal(&self, signal: libc::c_int) -> Sent {
        // Under the lock: the editor is not waited for meanwhile, so its number is its
        // own.
        let running = self.running();
        match *running {
            State::Running(pid) => {
                // SAFETY: a plain system call, to a process of ours not waited for yet.
                unsafe { libc::kill(pid, signal) };
                Sent::Yes
            }
            State::Starting => Sent::NotYet,
            State::Ended => Sent::Never,
        }
    }

    /// Runs the editor on the file and waits; meanwhile it can be sent signals with
    /// [`Editor::signal`]. True if it ended successfully.
    #[expect(
        clippy::disallowed_methods,
        reason = "the editor has the terminal until it ends; called inside spawn_blocking"
    )]
    pub fn run(&self, argv: &[String], file: &Path) -> io::Result<bool> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        // In the app's own process group: the editor has the terminal, its keys and
        // `Ctrl-Z`, as the app had them.
        let spawned = Command::new(program).args(args).arg(file).spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(err) => {
                *self.running() = State::Ended;
                return Err(err);
            }
        };
        // Never 0 or below: `kill` would take that for a whole group.
        if let Some(pid) = libc::pid_t::try_from(child.id())
            .ok()
            .filter(|pid| *pid > 0)
        {
            *self.running() = State::Running(pid);
            wait_without_reaping(pid);
        }
        // From here on no signal is sent to its number: once waited for, it may be
        // another's.
        *self.running() = State::Ended;
        Ok(child.wait()?.success())
    }
}

/// Waits until process `pid`, a child of ours, has ended, but leaves it to be waited
/// for: until then its number stays its own. Where this cannot be done, it returns at
/// once, and the editor gets no signals passed on.
#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn wait_without_reaping(pid: libc::pid_t) {
    let Ok(id) = libc::id_t::try_from(pid) else {
        return;
    };
    loop {
        // SAFETY: zeroes are a valid `siginfo_t`, which only the call writes into.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: a system call with a valid pointer to the `siginfo_t` above.
        let waited =
            unsafe { libc::waitid(libc::P_PID, id, &mut info, libc::WEXITED | libc::WNOWAIT) };
        if waited == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn wait_without_reaping(_pid: libc::pid_t) {}

/// Runs the editor on the file and waits, with no signal to pass on. True if it ended
/// successfully.
#[cfg(test)]
pub fn run_command(argv: &[String], file: &Path) -> io::Result<bool> {
    Editor::default().run(argv, file)
}

/// The whole round trip: the draft goes into a file in `dir`, `runner` runs the editor
/// on it (see [`Editor::run`]), and what is left in the file, read up to [`MAX_TEXT`],
/// is judged. The file is removed, except one longer than that: see [`edit_keeping`],
/// which the app uses (here such a file is kept in `dir`'s `kept-edits`).
#[cfg(test)]
pub fn edit(
    request: &Request,
    dir: &Path,
    runner: impl FnOnce(&[String], &Path) -> io::Result<bool>,
) -> Outcome {
    edit_keeping(request, dir, &dir.join("kept-edits"), runner).0
}

/// What `edit` does, and where a file longer than [`MAX_TEXT`] was kept. Such a file is not
/// read, and not thrown away or cut either: the draft stays as it was
/// ([`Failure::TooLarge`]), and the file is moved into `keep_in` (the profile's
/// [`kept_edits_dir`](crate::paths::Paths::kept_edits_dir)), which the app never
/// empties; if it cannot be, it stays with its folder, renamed so that no sweep takes
/// it. The user is told where. An editor that could not be started left nothing to
/// read. One that ended with an error (or was killed) did: what it saved may be all
/// there is of what was written (C3-7).
pub fn edit_keeping(
    request: &Request,
    dir: &Path,
    keep_in: &Path,
    runner: impl FnOnce(&[String], &Path) -> io::Result<bool>,
) -> (Outcome, Option<Kept>) {
    let Ok(file) = TempFile::create(dir, &request.text) else {
        return (Outcome::Failed(Failure::TempFile), None);
    };
    let ran = runner(&request.argv, file.path());
    let left = match ran {
        Ok(_) => read_at_most(file.path(), MAX_TEXT),
        Err(_) => Err(io::Error::from(io::ErrorKind::NotFound)),
    };
    if left
        .as_ref()
        .is_err_and(|err| err.kind() == io::ErrorKind::FileTooLarge)
    {
        return (Outcome::Failed(Failure::TooLarge), Some(file.keep(keep_in)));
    }
    drop(file);
    (decide(&request.text, ran, left), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh empty directory for one test, removed at its end.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "matrix-rat-test-{name}-{}-{}",
                std::process::id(),
                crate::time::SystemTime::now()
                    .duration_since(crate::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn files(&self) -> usize {
            fs::read_dir(&self.0).unwrap().count()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// An "editor": `sh -c script`, which gets the file as `$1`.
    fn sh(script: &str) -> Vec<String> {
        ["sh", "-c", script, "sh"].map(str::to_owned).to_vec()
    }

    fn run(text: &str, argv: Vec<String>, dir: &Dir) -> Outcome {
        let request = Request {
            argv,
            text: text.to_owned(),
        };
        let outcome = edit(&request, &dir.0, run_command);
        // Whatever happened, nothing is left behind.
        assert_eq!(dir.files(), 0);
        outcome
    }

    #[test]
    fn the_command_is_split_like_a_shell_would() {
        let words = |visual, editor| command(visual, editor);
        assert_eq!(words(None, Some("vim")), Ok(vec!["vim".to_owned()]));
        assert_eq!(
            words(None, Some("code --wait")),
            Ok(vec!["code".to_owned(), "--wait".to_owned()])
        );
        assert_eq!(
            words(Some("emacsclient -t"), Some("nano")),
            Ok(vec!["emacsclient".to_owned(), "-t".to_owned()])
        );
        assert_eq!(
            words(Some("'my editor' --opt \"a b\" c\\ d"), None),
            Ok(["my editor", "--opt", "a b", "c d"]
                .map(str::to_owned)
                .to_vec())
        );
        // An empty $VISUAL does not hide $EDITOR.
        assert_eq!(words(Some("  "), Some("nano")), Ok(vec!["nano".to_owned()]));
        assert_eq!(words(Some(""), Some("")), Err(Failure::NotSet));
        assert_eq!(words(None, None), Err(Failure::NotSet));
        assert_eq!(words(None, Some("vim 'oops")), Err(Failure::BadCommand));
    }

    #[test]
    fn the_file_is_private_markdown_and_goes_away() {
        let dir = Dir::new("file");
        let file = TempFile::create(&dir.0, "hello\nworld").unwrap();
        let path = file.path().to_owned();
        // In a folder of its own there, owner-only.
        let own = path.parent().unwrap().to_owned();
        assert_eq!(own.parent(), Some(dir.0.as_path()));
        assert_eq!(
            fs::metadata(&own).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(path.extension().unwrap(), "md");
        assert_eq!(fs::read_to_string(&path).unwrap(), "hello\nworld");
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        // Another file is another file.
        let other = TempFile::create(&dir.0, "").unwrap();
        assert_ne!(other.path(), path);
        drop(file);
        assert!(!path.exists());
        assert!(!own.exists());
        assert!(other.path().exists());
    }

    /// A6-10: what the editor puts beside the file (vim's swap file, a backup) holds the
    /// draft too, and goes with it. Before, the file lay in the shared folder itself,
    /// where these stayed, and the folder of the fallback was not removed while they
    /// were in it.
    #[test]
    fn what_the_editor_leaves_beside_the_file_goes_with_it() {
        let dir = Dir::new("swap");
        let litter = sh("printf draft > \"$1.swp\"; printf draft > \"$1~\"");
        // `run` checks that nothing is left.
        assert_eq!(run("draft", litter.clone(), &dir), Outcome::Unchanged);
        // The same in the system's temporary folder, when the profile's cannot be used.
        let blocker = dir.0.join("blocker");
        fs::write(&blocker, "").unwrap();
        let request = Request {
            argv: litter,
            text: "draft".to_owned(),
        };
        let mut own = None;
        let outcome = edit(&request, &blocker.join("sub"), |argv, file| {
            own = file.parent().map(Path::to_owned);
            run_command(argv, file)
        });
        assert_eq!(outcome, Outcome::Unchanged);
        let own = own.unwrap();
        assert!(own.starts_with(std::env::temp_dir()));
        assert!(!own.exists());
    }

    /// A6-10: a link where the folder should be is not followed: the draft would be
    /// written wherever it leads.
    #[test]
    fn a_link_is_not_taken_for_the_folder() {
        let dir = Dir::new("link");
        let elsewhere = dir.0.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let file = TempFile::create(&link, "x").unwrap();
        assert!(!file.path().starts_with(&link));
        assert!(file.path().starts_with(std::env::temp_dir()));
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    /// A6-10: the folders of a killed run's edits are swept, with what is in them, by
    /// our names only; a link is not followed.
    #[test]
    fn the_leftovers_of_a_killed_run_are_swept_and_nothing_else() {
        let dir = Dir::new("sweep");
        let left = TempFile::create(&dir.0, "draft").unwrap();
        fs::write(left.path().with_extension("md.swp"), "draft").unwrap();
        let own = left.path().parent().unwrap().to_owned();
        std::mem::forget(left);
        fs::write(dir.0.join("pasted-20261115-143012.png"), "x").unwrap();
        fs::write(dir.0.join("compose-file"), "not a folder of ours").unwrap();
        remove_leftovers(&dir.0);
        assert!(!own.exists());
        let mut names: Vec<String> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["compose-file", "pasted-20261115-143012.png"]);
        remove_leftovers(&dir.0.join("none"));
        let elsewhere = Dir::new("sweep-elsewhere");
        let kept = TempFile::create(&elsewhere.0, "draft").unwrap();
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&elsewhere.0, &link).unwrap();
        remove_leftovers(&link);
        assert!(kept.path().exists());
    }

    fn grow(bytes: u64) -> Vec<String> {
        sh(&format!(
            "head -c {bytes} /dev/zero | tr '\\000' a > \"$1\""
        ))
    }

    /// A6-10: what the editor left is read up to a limit: a file grown past it is not
    /// read into memory, and the draft stays as it was. Before, all of it was read and
    /// became the draft.
    #[test]
    fn a_file_grown_past_the_limit_is_not_read() {
        let dir = Dir::new("huge");
        let Outcome::Text(text) = run("draft", grow(MAX_TEXT), &dir) else {
            panic!("as much as the limit is read");
        };
        assert_eq!(text.len() as u64, MAX_TEXT);
        // The reading stops past the limit, whatever the file's size.
        let file = dir.0.join("big");
        fs::write(&file, vec![b'a'; 100]).unwrap();
        assert_eq!(
            read_at_most(&file, 10).unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
        assert_eq!(read_at_most(&file, 100).unwrap().len(), 100);
        fs::remove_file(&file).unwrap();
    }

    /// Review M4: a file grown past the limit is refused with a reason of its own,
    /// and kept, whole and owner-only, in the profile's folder for that, which outlives
    /// a logout and a restart (the runtime folder and the system's temporary one do
    /// not); the draft stays as it was. Before, it was thrown away, and the reason
    /// given was that it could not be read.
    #[test]
    fn a_file_grown_past_the_limit_is_kept_with_the_profile() {
        let dir = Dir::new("kept");
        let keep_in = dir.0.join("data").join("kept-edits");
        let request = Request {
            argv: grow(MAX_TEXT + 1),
            text: "draft".to_owned(),
        };
        let compose = dir.0.join("compose");
        let (outcome, kept) = edit_keeping(&request, &compose, &keep_in, run_command);
        assert_eq!(outcome, Outcome::Failed(Failure::TooLarge));
        let Some(Kept::Moved(file)) = kept else {
            panic!("moved to the profile");
        };
        assert_eq!(file.parent(), Some(keep_in.as_path()));
        assert!(
            file.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(KEPT_FILE)
        );
        assert_eq!(fs::metadata(&file).unwrap().len(), MAX_TEXT + 1);
        assert_eq!(
            fs::metadata(&keep_in).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Nothing stays where the editor had it.
        assert_eq!(fs::read_dir(&compose).unwrap().count(), 0);
        assert!(Failure::TooLarge.message().contains("1 MiB"));
        // From the system's temporary folder, the same; and the one kept before stays.
        let blocker = dir.0.join("blocker");
        fs::write(&blocker, "").unwrap();
        let (outcome, kept) = edit_keeping(&request, &blocker.join("sub"), &keep_in, run_command);
        assert_eq!(outcome, Outcome::Failed(Failure::TooLarge));
        assert!(matches!(kept, Some(Kept::Moved(_))));
        assert_eq!(fs::read_dir(&keep_in).unwrap().count(), 2);
        assert!(file.exists());
    }

    /// Review M4: a file that cannot be moved to the profile is left where the editor
    /// had it, its folder renamed so that the sweep does not take it, and the user is
    /// told so. It is never lost.
    #[test]
    fn a_file_that_cannot_be_moved_is_left_where_it_is() {
        let dir = Dir::new("kept-left");
        let in_the_way = dir.0.join("in-the-way");
        fs::write(&in_the_way, "").unwrap();
        let request = Request {
            argv: grow(MAX_TEXT + 1),
            text: "draft".to_owned(),
        };
        let compose = dir.0.join("compose");
        let (outcome, kept) = edit_keeping(&request, &compose, &in_the_way, run_command);
        assert_eq!(outcome, Outcome::Failed(Failure::TooLarge));
        let Some(Kept::LeftAt(folder)) = kept else {
            panic!("left where it was");
        };
        assert_eq!(folder.parent(), Some(compose.as_path()));
        assert!(
            folder
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(KEPT)
        );
        let file = folder.join(FILE_NAME);
        assert_eq!(fs::metadata(&file).unwrap().len(), MAX_TEXT + 1);
        remove_leftovers(&compose);
        assert!(file.exists(), "not swept");
        assert_eq!(format!("{:?}", Kept::LeftAt(folder)), "Kept::LeftAt");
    }

    /// Review M4: across file systems the file is copied, whole and written through;
    /// a copy that fails leaves nothing half-written, and a file that is there is
    /// never replaced.
    #[test]
    fn a_copy_is_whole_or_not_there() {
        let dir = Dir::new("kept-copy");
        let from = dir.0.join("from");
        fs::write(&from, vec![b'a'; 3 << 20]).unwrap();
        let target = dir.0.join("target");
        copy_into(&from, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), fs::read(&from).unwrap());
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // There already: refused, and left as it is.
        fs::write(&target, "mine").unwrap();
        assert_eq!(
            copy_into(&from, &target).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&target).unwrap(), b"mine");
        // A source that cannot be read (a folder): nothing stays.
        let broken = dir.0.join("broken");
        assert!(copy_into(&dir.0, &broken).is_err());
        assert!(!broken.exists());
        // And a link the editor left is not followed.
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&from, &link).unwrap();
        assert!(move_into(&link, &dir.0.join("keep")).is_err());
        assert!(!dir.0.join("keep").exists());
    }

    /// Review M4: an editor that could not be started left nothing to read, and what
    /// is in the file is not looked at. (Before, it was read all the same: here it
    /// would have been taken for too long, and kept.)
    #[test]
    fn what_an_editor_that_did_not_start_left_is_not_read() {
        let dir = Dir::new("not-started");
        let request = Request {
            argv: vec!["editor".to_owned()],
            text: "draft".to_owned(),
        };
        let (outcome, kept) =
            edit_keeping(&request, &dir.0, &dir.0.join("kept-edits"), |_, file| {
                fs::write(file, vec![b'a'; MAX_TEXT as usize + 1])?;
                Err(io::Error::from(io::ErrorKind::NotFound))
            });
        assert_eq!(outcome, Outcome::Failed(Failure::Launch));
        assert!(kept.is_none());
        assert_eq!(dir.files(), 0);
    }

    /// Review N2: while an editor can be sent signals, its number is its own: it has
    /// not been waited for, so no other process can have the number. Checked under the
    /// same lock `signal` takes, over many editors that end at once, with signals
    /// being sent all the while.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_editor_that_can_be_sent_signals_is_never_one_waited_for() {
        let dir = Dir::new("signal-race");
        let file = dir.0.join("file");
        fs::write(&file, "").unwrap();
        let editor = Editor::default();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let checker = {
            let (editor, done) = (editor.clone(), Arc::clone(&done));
            std::thread::spawn(move || {
                let (mut checked, mut sent) = (0, 0);
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    {
                        let state = editor.running();
                        if let State::Running(pid) = *state {
                            assert!(
                                Path::new(&format!("/proc/{pid}")).exists(),
                                "not waited for yet"
                            );
                            checked += 1;
                        }
                    }
                    if editor.signal(0) == Sent::Yes {
                        sent += 1;
                    }
                }
                (checked, sent)
            })
        };
        for _ in 0..200 {
            assert!(editor.run(&["true".to_owned()], &file).unwrap());
        }
        done.store(true, std::sync::atomic::Ordering::Release);
        let (checked, sent) = checker.join().unwrap();
        assert!(checked + sent > 0, "the editors were seen running");
    }

    #[test]
    fn nothing_of_the_file_or_the_editor_is_in_debug_output() {
        let dir = Dir::new("debug-secret");
        let file = TempFile::create(&dir.0, "secret").unwrap();
        assert_eq!(format!("{file:?}"), "TempFile");
        let editor = Editor::default();
        assert_eq!(format!("{editor:?}"), "Editor");
    }

    #[test]
    fn a_missing_directory_is_made_owner_only() {
        let dir = Dir::new("make");
        let inner = dir.0.join("matrix-rat");
        let file = TempFile::create(&inner, "x").unwrap();
        assert!(file.path().starts_with(&inner));
        let mode = fs::metadata(&inner).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{mode:o}");
    }

    #[test]
    fn an_unusable_directory_falls_back_to_the_system_one() {
        // A file where the directory should be.
        let dir = Dir::new("fallback");
        let blocker = dir.0.join("blocker");
        fs::write(&blocker, "").unwrap();
        let file = TempFile::create(&blocker.join("sub"), "x").unwrap();
        assert!(file.path().starts_with(std::env::temp_dir()));
        let path = file.path().to_owned();
        let own = path.parent().unwrap().to_owned();
        assert_ne!(
            own,
            std::env::temp_dir(),
            "not in the shared directory itself"
        );
        assert_eq!(
            fs::metadata(&own).unwrap().permissions().mode() & 0o777,
            0o700
        );
        drop(file);
        assert!(!path.exists());
        assert!(!own.exists());
    }

    #[test]
    fn what_the_editor_adds_comes_back() {
        let dir = Dir::new("append");
        let outcome = run("draft", sh("printf '\\nmore\\n' >> \"$1\""), &dir);
        assert_eq!(outcome, Outcome::Text("draft\nmore".to_owned()));
    }

    #[test]
    fn the_editor_sees_the_draft() {
        let dir = Dir::new("sees");
        // It copies the file it was given over its own: the text is changed to what it saw
        // plus a marker, so the draft must have been in the file.
        let outcome = run(
            "one\ntwo",
            sh("{ cat \"$1\"; printf ' seen'; } > \"$1.new\" && mv \"$1.new\" \"$1\""),
            &dir,
        );
        assert_eq!(outcome, Outcome::Text("one\ntwo seen".to_owned()));
    }

    #[test]
    fn a_failing_editor_keeps_only_what_it_saved() {
        let dir = Dir::new("fail");
        // It wrote something, and then it failed: what it saved is kept (C3-7).
        let outcome = run("draft", sh("printf 'saved' > \"$1\"; exit 1"), &dir);
        assert_eq!(outcome, Outcome::Kept("saved".to_owned()));
        // It saved nothing new: the draft is as it was.
        let outcome = run("draft", sh("exit 1"), &dir);
        assert_eq!(outcome, Outcome::Failed(Failure::Exit));
        let outcome = run("draft", vec!["/nonexistent/editor".to_owned()], &dir);
        assert_eq!(outcome, Outcome::Failed(Failure::Launch));
        let outcome = run("draft", Vec::new(), &dir);
        assert_eq!(outcome, Outcome::Failed(Failure::Launch));
    }

    #[test]
    fn an_emptied_file_deletes_the_draft_but_only_one_that_had_text() {
        let dir = Dir::new("empty");
        let empty = sh(": > \"$1\"");
        assert_eq!(
            run("draft", empty.clone(), &dir),
            Outcome::Text(String::new())
        );
        // Blank space only is the same as nothing.
        assert_eq!(
            run("draft", sh("printf ' \\n\\n' > \"$1\""), &dir),
            Outcome::Text(String::new())
        );
        // Nothing before and nothing after: nothing happened.
        assert_eq!(run("", empty, &dir), Outcome::Unchanged);
    }

    #[test]
    fn the_same_text_is_no_change_whatever_the_editor_does_to_the_end() {
        let dir = Dir::new("same");
        assert_eq!(run("a\nb", sh("true"), &dir), Outcome::Unchanged);
        assert_eq!(
            run("a\nb", sh("printf 'a\\r\\nb\\r\\n\\r\\n' > \"$1\""), &dir),
            Outcome::Unchanged
        );
    }

    #[test]
    fn line_endings_are_unix_and_the_file_must_be_text() {
        let dir = Dir::new("ends");
        assert_eq!(
            run(
                "x",
                sh("printf '\\357\\273\\277a\\r\\nb\\rc\\n' > \"$1\""),
                &dir
            ),
            Outcome::Text("a\nb\nc".to_owned())
        );
        assert_eq!(
            run("x", sh("printf '\\377\\376bad' > \"$1\""), &dir),
            Outcome::Failed(Failure::Unreadable)
        );
        // Removing the file is a way of leaving nothing readable.
        assert_eq!(
            run("x", sh("rm \"$1\""), &dir),
            Outcome::Failed(Failure::Unreadable)
        );
    }
}
