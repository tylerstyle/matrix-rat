//! Where the app keeps what lasts from one run to the next: the configuration, the
//! user's themes, the kept notes and the saved messages. `App` reads and writes them
//! through the [`Storage`] the shell gave it, by [`Key`], and touches no file itself.
//!
//! On this system [`FsStorage`] keeps them in the files they have always been in, and
//! writes each the way it always was: the configuration and the themes in the shared
//! configuration folder (readable by others, as the user's umask has it), the notes
//! and the saved messages in the profile's data folder, readable by the user only;
//! each replaced in one step (a new file next to it, renamed into its place), and put
//! on the disk before and after ([`write_whole`]).
//! A shell without files (the browser's) keeps them in its own storage, which can
//! refuse (full, private mode): every operation can fail.

use std::io;
#[cfg(not(target_family = "wasm"))]
use std::io::{Read, Write};
#[cfg(not(target_family = "wasm"))]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
#[cfg(not(target_family = "wasm"))]
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

#[cfg(not(target_family = "wasm"))]
use crate::paths::Paths;

/// What is kept.
#[derive(Clone, PartialEq, Eq)]
pub enum Key {
    /// The settings (`config.toml`), shared by all profiles.
    Config,
    /// A theme of the user's, by name (`themes/<name>.toml`), shared by all profiles.
    Theme(String),
    /// The transcripts and translations `keep_notes` keeps (`notes.json`): message
    /// text, the profile's own.
    Notes,
    /// The saved messages and their reminders (`saved.json`), the profile's own.
    Saved,
    /// Recently used emoji (`recent-emoji.json`), the profile's own.
    RecentEmoji,
}

/// Where a page of the browser leaves the drafts that its store had not confirmed as it went
/// (`app/drafts/reload.rs`). No [`Key`]: the page sees to it itself. It has the login's storage, and
/// gives way to what that needs.
pub const DRAFTS_LEFT_KEY: &str = "mr.pending_drafts";

/// Hand-written: a theme's name is the user's own choice.
impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Config => "Config",
            Self::Theme(_) => "Theme(..)",
            Self::Notes => "Notes",
            Self::Saved => "Saved",
            Self::RecentEmoji => "RecentEmoji",
        })
    }
}

/// What [`Storage::remove`] takes away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// What is kept under the key.
    Value,
    /// That, and whatever was set aside or left half written for it: nothing of it
    /// stays (an explicit logout).
    All,
}

/// How [`Storage::set_aside`] keeps what it sets aside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aside {
    /// Moved out of the way: nothing is kept under the key afterwards.
    Move,
    /// Copied, readable by the user only: the key keeps what it has.
    Copy,
}

/// What [`Storage::list`] lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listing {
    /// The names [`Key::Theme`] finds something under, in no order.
    Themes,
}

/// The app's persistence. Synchronous: what is kept is small, and read or written
/// only on an action of the user's or once at a login.
pub trait Storage {
    /// What is kept under `key`; `None` where nothing is.
    fn read(&self, key: &Key) -> Result<Option<Vec<u8>>>;
    /// Whether something is kept under `key`.
    fn exists(&self, key: &Key) -> bool;
    /// Keeps `bytes` under `key` in place of what was there, in one step: a failed
    /// write leaves the old value.
    fn write(&self, key: &Key, bytes: &[u8]) -> Result<()>;
    /// Takes away what is kept under `key` (see [`Removal`]). Nothing there is fine.
    fn remove(&self, key: &Key, what: Removal) -> Result<()>;
    /// The names kept of one kind.
    fn list(&self, of: Listing) -> Result<Vec<String>>;
    /// Sets what is kept under `key` aside as `label`, next to it, never over
    /// something set aside before (`label`, `label.1`, `label.2`…, up to a bound).
    fn set_aside(&self, key: &Key, label: &str, how: Aside) -> Result<()>;
    /// Where `key` is kept, for a message to the user (never for the log): the
    /// file's path on this system.
    fn describe(&self, key: &Key) -> String;
    /// For tests: the files, to name the one a test uses.
    #[cfg(test)]
    fn files(&mut self) -> Option<&mut FsStorage> {
        None
    }
}

/// What is kept under `key` as text. Not UTF-8 is an error, as reading a file to a
/// string has it.
pub fn read_text(storage: &dyn Storage, key: &Key) -> Result<Option<String>> {
    let Some(bytes) = storage.read(key)? else {
        return Ok(None);
    };
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "stream did not contain valid UTF-8",
            )
        })
        .with_context(|| format!("could not read {}", storage.describe(key)))
}

/// What is kept under `key`, which was just found there: gone since is an error, as
/// it was when the file was read by its path.
pub fn read_found(storage: &dyn Storage, key: &Key) -> Result<String> {
    read_text(storage, key)?
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        .with_context(|| format!("could not read {}", storage.describe(key)))
}

#[cfg(not(target_family = "wasm"))]
/// The files the app has always kept, each where and how it always was.
#[derive(Clone, Default)]
pub struct FsStorage {
    config_file: PathBuf,
    themes_dir: PathBuf,
    notes_file: PathBuf,
    saved_file: PathBuf,
    recent_emoji_file: PathBuf,
}

#[cfg(not(target_family = "wasm"))]
/// Hand-written: the paths name the user's home folder.
impl std::fmt::Debug for FsStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FsStorage")
    }
}

#[cfg(not(target_family = "wasm"))]
/// Files put aside under one label; beyond that nothing is put aside.
pub const ASIDE_MOST: usize = 20;

#[cfg(not(target_family = "wasm"))]
impl FsStorage {
    /// The profile's files: the configuration and the themes in the shared
    /// configuration folder, the notes and the saved messages in its data folder.
    pub fn new(paths: &Paths) -> Self {
        Self {
            config_file: paths.config_file(),
            themes_dir: paths.themes_dir(),
            notes_file: paths.notes_file(),
            saved_file: paths.saved_file(),
            recent_emoji_file: paths.recent_emoji_file(),
        }
    }

    /// The configuration in `file` (for reading a configuration by its path).
    pub fn with_config(self, file: impl Into<PathBuf>) -> Self {
        Self {
            config_file: file.into(),
            ..self
        }
    }

    fn path(&self, key: &Key) -> PathBuf {
        match key {
            Key::Config => self.config_file.clone(),
            Key::Theme(name) => self.themes_dir.join(format!("{name}.toml")),
            Key::Notes => self.notes_file.clone(),
            Key::Saved => self.saved_file.clone(),
            Key::RecentEmoji => self.recent_emoji_file.clone(),
        }
    }
}

#[cfg(test)]
impl FsStorage {
    pub fn with_themes(self, dir: impl Into<PathBuf>) -> Self {
        Self {
            themes_dir: dir.into(),
            ..self
        }
    }

    pub fn with_notes(self, file: impl Into<PathBuf>) -> Self {
        Self {
            notes_file: file.into(),
            ..self
        }
    }

    pub fn with_saved(self, file: impl Into<PathBuf>) -> Self {
        Self {
            saved_file: file.into(),
            ..self
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl Storage for FsStorage {
    fn read(&self, key: &Key) -> Result<Option<Vec<u8>>> {
        let path = self.path(key);
        match key {
            Key::Config | Key::Theme(_) => match std::fs::read_to_string(&path) {
                Ok(text) => Ok(Some(text.into_bytes())),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(err).with_context(|| format!("could not read {}", path.display())),
            },
            Key::Notes => {
                let meta = match std::fs::symlink_metadata(&path) {
                    Ok(meta) => meta,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(err) => return Err(err.into()),
                };
                // A link is not followed, and a folder is not ours: none (a write puts
                // a file of our own in a link's place, leaving what it points to, and
                // fails on a folder).
                if !meta.file_type().is_file() {
                    return Ok(None);
                }
                // Larger than anything we write: not read into memory, nor taken for
                // nothing, which the next save would write over.
                if meta.len() > crate::notes::MAX_FILE {
                    return Err(io::Error::other("too large").into());
                }
                Ok(Some(std::fs::read(&path)?))
            }
            Key::Saved => {
                Ok(read_bounded(&path, crate::saved::MAX_FILE_BYTES)?.map(String::into_bytes))
            }
            Key::RecentEmoji => {
                Ok(read_bounded(&path, crate::emoji::MAX_RECENT_FILE_BYTES)?
                    .map(String::into_bytes))
            }
        }
    }

    fn exists(&self, key: &Key) -> bool {
        self.path(key).exists()
    }

    fn write(&self, key: &Key, bytes: &[u8]) -> Result<()> {
        let path = self.path(key);
        match key {
            Key::Config | Key::Theme(_) => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                // A link (home-manager's, say) is written through: the file it points
                // to is replaced, and the link stays a link.
                let linked = std::fs::symlink_metadata(&path)
                    .is_ok_and(|meta| meta.file_type().is_symlink());
                let target = if linked {
                    std::fs::canonicalize(&path).with_context(|| {
                        format!("could not write {}: it links to nothing", path.display())
                    })?
                } else {
                    path.clone()
                };
                write_whole(&target, bytes, Readers::AsUmask).with_context(|| {
                    if linked {
                        format!(
                            "could not write {}, where {} links to",
                            target.display(),
                            path.display()
                        )
                    } else {
                        format!("could not write {}", path.display())
                    }
                })
            }
            Key::Notes | Key::Saved | Key::RecentEmoji => {
                // An older build's half-written file, by the name it used: the
                // profile's own (one program at a time has a profile open).
                let _ = std::fs::remove_file(path.with_extension("json.new"));
                Ok(write_whole(&path, bytes, Readers::Owner)?)
            }
        }
    }

    fn remove(&self, key: &Key, what: Removal) -> Result<()> {
        let path = self.path(key);
        match (key, what) {
            (_, Removal::Value) => Ok(remove_if_there(&path)?),
            (Key::Saved | Key::RecentEmoji, Removal::All) => {
                remove_with_siblings(&path);
                Ok(())
            }
            (Key::Notes, Removal::All) => {
                // With what was set aside (`notes.json.damaged`): message text, which a
                // logout takes too.
                let value = remove_if_there(&path);
                remove_with_siblings(&path);
                Ok(value?)
            }
            (Key::Config | Key::Theme(_), Removal::All) => {
                let value = remove_if_there(&path);
                let pending = remove_if_there(&path.with_extension("toml.new"));
                remove_written_halves(&path);
                Ok(value.and(pending)?)
            }
        }
    }

    fn list(&self, of: Listing) -> Result<Vec<String>> {
        match of {
            Listing::Themes => Ok(std::fs::read_dir(&self.themes_dir)?
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
                .filter_map(|path| path.file_stem().and_then(|s| s.to_str()).map(str::to_owned))
                .collect()),
        }
    }

    fn set_aside(&self, key: &Key, label: &str, how: Aside) -> Result<()> {
        let path = self.path(key);
        let name = path
            .file_name()
            .map(|name| format!("{}.{label}", name.to_string_lossy()))
            .ok_or_else(|| io::Error::other("nothing to set aside"))?;
        match how {
            Aside::Move => {
                set_aside_path(&path, label)?;
            }
            Aside::Copy => {
                let copy = free_name(&path, &name)
                    .ok_or_else(|| io::Error::other("no name left for the copy"))?;
                copy_private(&path, &copy)?;
            }
        }
        Ok(())
    }

    fn describe(&self, key: &Key) -> String {
        self.path(key).display().to_string()
    }

    #[cfg(test)]
    fn files(&mut self) -> Option<&mut FsStorage> {
        Some(self)
    }
}

#[cfg(not(target_family = "wasm"))]
/// The file's text, of at most `most` bytes; `None` if there is no file. A larger
/// file is an error, read no further than one byte beyond.
fn read_bounded(file: &Path, most: u64) -> io::Result<Option<String>> {
    let opened = match std::fs::File::open(file) {
        Ok(opened) => opened,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut text = String::new();
    // One byte more than allowed tells a file that is too large from one that fits.
    opened.take(most + 1).read_to_string(&mut text)?;
    if text.len() as u64 > most {
        return Err(io::Error::other("too large"));
    }
    Ok(Some(text))
}

#[cfg(not(target_family = "wasm"))]
/// Removes `file`; not there is fine.
fn remove_if_there(file: &Path) -> io::Result<()> {
    match std::fs::remove_file(file) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(not(target_family = "wasm"))]
/// Moves `path` aside as `<name>.<label>` (or `.1`, `.2`…), never overwriting an
/// existing file set aside earlier.
pub(crate) fn set_aside_path(path: &Path, label: &str) -> io::Result<()> {
    let name = path
        .file_name()
        .map(|name| format!("{}.{label}", name.to_string_lossy()))
        .ok_or_else(|| io::Error::other("nothing to set aside"))?;
    let aside = free_name(path, &name).ok_or_else(|| io::Error::other("no name left"))?;
    std::fs::rename(path, aside)
}

#[cfg(not(target_family = "wasm"))]
/// Removes `file` and everything next to it whose name starts with its name and a
/// dot: what was put aside, and a write's leftover. Best effort.
pub(crate) fn remove_with_siblings(file: &Path) {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|found| found == name || found.starts_with(&format!("{name}.")));
        if ours {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(not(target_family = "wasm"))]
/// `name` next to `file`, or `name.1`, `name.2`…: the first that is not taken, so
/// that what was put aside earlier is not written over.
pub(crate) fn free_name(file: &Path, name: &str) -> Option<PathBuf> {
    aside_names(file, name).find(|candidate| {
        matches!(
            std::fs::symlink_metadata(candidate),
            Err(err) if err.kind() == io::ErrorKind::NotFound
        )
    })
}

#[cfg(not(target_family = "wasm"))]
/// All the names that [`free_name`] chooses from.
pub(crate) fn aside_names(file: &Path, name: &str) -> impl Iterator<Item = PathBuf> {
    (0..ASIDE_MOST).map(move |n| match n {
        0 => file.with_file_name(name),
        n => file.with_file_name(format!("{name}.{n}")),
    })
}

#[cfg(not(target_family = "wasm"))]
/// Copies `source` into a new file at `target`, readable by the user only, and
/// waits for it to reach the disk.
fn copy_private(source: &Path, target: &Path) -> io::Result<()> {
    let bytes = std::fs::read(source)?;
    let written = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(target)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(&bytes)?;
        file.sync_all()
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(target);
    }
    written
}

#[cfg(not(target_family = "wasm"))]
/// Who may read a file [`write_whole`] writes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Readers {
    /// As the user's umask has it, for a new file (the shared configuration).
    AsUmask,
    /// The user only (0600).
    Owner,
}

#[cfg(not(target_family = "wasm"))]
/// Writes made by this program, for the names of their new files.
static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(not(target_family = "wasm"))]
/// The numbers of the writes under way in this program: their new files are no leftovers
/// ([`remove_written_halves`]).
static UNDER_WAY: std::sync::Mutex<std::collections::BTreeSet<u64>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

#[cfg(not(target_family = "wasm"))]
/// One write under way, by its number; over when dropped.
struct UnderWay(u64);

#[cfg(not(target_family = "wasm"))]
impl UnderWay {
    fn begin() -> Self {
        let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        crate::locks::lock_or_recover(&UNDER_WAY).insert(n);
        Self(n)
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for UnderWay {
    fn drop(&mut self) {
        crate::locks::lock_or_recover(&UNDER_WAY).remove(&self.0);
    }
}

#[cfg(not(target_family = "wasm"))]
/// Writes `bytes` to a new file next to `path` and puts it in `path`'s place in one
/// step. The new file's name is this write's own (`<name>.<pid>-<n>.new`), so two
/// programs saving one file at once (two profiles, one configuration) never write into
/// the same one; whatever lies at an older build's name is not written through. The file
/// is on the disk before it takes the old one's place, and the folder after: a crash
/// leaves one of the two whole. On a failure the new file goes again.
pub(crate) fn write_whole(path: &Path, bytes: &[u8], readers: Readers) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("no file name"))?;
    let write = UnderWay::begin();
    let mut temporary = name.to_os_string();
    temporary.push(format!(".{}-{}.new", std::process::id(), write.0));
    let temporary = path.with_file_name(temporary);
    // A leftover of a program that had this one's number before: its mode is not known.
    let _ = std::fs::remove_file(&temporary);
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        if readers == Readers::Owner {
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        if readers == Readers::Owner {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
        return written;
    }
    // The rename on the disk too. Best effort: not every file system syncs a folder.
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty())
        && let Ok(dir) = std::fs::File::open(dir)
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
/// Removes what [`write_whole`] left of `file`, or of a numbered one beside it
/// ([`aside_names`]), when it was cut short (`<name>.<pid>-<n>.new`): files only, no link and no folder, and none this program is
/// writing now. Another program's number says nothing: after a restart of the system any
/// program may have it. So this is for files one program at a time writes, as the lock
/// has it for a profile's, or for a file that is going away. Best effort.
pub(crate) fn remove_written_halves(file: &Path) {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let left = entry
            .file_name()
            .to_str()
            .and_then(|found| written_half(name, found))
            .is_some_and(|(pid, n)| {
                pid.parse() != Ok(std::process::id())
                    || !n
                        .parse()
                        .is_ok_and(|n: u64| crate::locks::lock_or_recover(&UNDER_WAY).contains(&n))
            });
        // The entry's own kind: a link is not followed.
        if left && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(not(target_family = "wasm"))]
/// The program's and the write's number in the name [`write_whole`] gives a new file of
/// `name`, or of `name.1`, `name.2`…; `None` for any other name.
fn written_half<'a>(name: &str, found: &'a str) -> Option<(&'a str, &'a str)> {
    let (pid, n) = found
        .strip_prefix(name)?
        .strip_prefix('.')?
        .strip_suffix(".new")?
        .split_once('-')?;
    let number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let pid = match pid.split_once('.') {
        Some((beside, pid)) if number(beside) => pid,
        _ => pid,
    };
    (number(pid) && number(n)).then_some((pid, n))
}

/// In memory, for the tests of what the app keeps: a handle that shares its
/// contents, so a test can look at what the app it was given wrote.
#[cfg(any(test, feature = "fuzzing"))]
#[derive(Clone, Default)]
pub struct MemStorage {
    kept: std::rc::Rc<std::cell::RefCell<MemKept>>,
}

/// What a [`MemStorage`] keeps: the values by name, and apart from them what was set
/// aside, by the name it was set aside from and its label (`label`, `label.1`…), so
/// no value's name (a theme `a.b`) is taken for something set aside.
#[cfg(any(test, feature = "fuzzing"))]
#[derive(Default)]
struct MemKept {
    entries: std::collections::BTreeMap<String, Vec<u8>>,
    asides: std::collections::BTreeMap<(String, String), Vec<u8>>,
}

#[cfg(any(test, feature = "fuzzing"))]
impl MemStorage {
    fn name(key: &Key) -> String {
        match key {
            Key::Config => "config".to_owned(),
            Key::Theme(name) => format!("theme/{name}"),
            Key::Notes => "notes".to_owned(),
            Key::Saved => "saved".to_owned(),
            Key::RecentEmoji => "recent_emoji".to_owned(),
        }
    }

    /// Every name kept (asides as `<key>.<label>`), in order.
    #[cfg(test)]
    pub fn names(&self) -> Vec<String> {
        let kept = self.kept.borrow();
        let mut names: Vec<String> = kept.entries.keys().cloned().collect();
        names.extend(
            kept.asides
                .keys()
                .map(|(name, label)| format!("{name}.{label}")),
        );
        names.sort();
        names
    }

    /// What is kept under each of [`Self::names`].
    #[cfg(test)]
    pub fn contents(&self) -> std::collections::BTreeMap<String, Vec<u8>> {
        let kept = self.kept.borrow();
        let asides = kept.asides.iter();
        let asides =
            asides.map(|((name, label), bytes)| (format!("{name}.{label}"), bytes.clone()));
        kept.entries.clone().into_iter().chain(asides).collect()
    }

    pub fn put(&self, key: &Key, bytes: &[u8]) {
        self.kept
            .borrow_mut()
            .entries
            .insert(Self::name(key), bytes.to_vec());
    }
}

#[cfg(any(test, feature = "fuzzing"))]
impl Storage for MemStorage {
    fn read(&self, key: &Key) -> Result<Option<Vec<u8>>> {
        Ok(self.kept.borrow().entries.get(&Self::name(key)).cloned())
    }

    fn exists(&self, key: &Key) -> bool {
        self.kept.borrow().entries.contains_key(&Self::name(key))
    }

    fn write(&self, key: &Key, bytes: &[u8]) -> Result<()> {
        self.put(key, bytes);
        Ok(())
    }

    fn remove(&self, key: &Key, what: Removal) -> Result<()> {
        let name = Self::name(key);
        let mut kept = self.kept.borrow_mut();
        kept.entries.remove(&name);
        if what == Removal::All {
            kept.asides.retain(|(from, _), _| *from != name);
        }
        Ok(())
    }

    fn list(&self, of: Listing) -> Result<Vec<String>> {
        match of {
            Listing::Themes => Ok(self
                .kept
                .borrow()
                .entries
                .keys()
                .filter_map(|name| name.strip_prefix("theme/"))
                .map(str::to_owned)
                .collect()),
        }
    }

    fn set_aside(&self, key: &Key, label: &str, how: Aside) -> Result<()> {
        let name = Self::name(key);
        let mut kept = self.kept.borrow_mut();
        let value = kept
            .entries
            .get(&name)
            .cloned()
            .ok_or_else(|| io::Error::other("nothing"))?;
        let aside = (0..ASIDE_MOST)
            .map(|n| match n {
                0 => (name.clone(), label.to_owned()),
                n => (name.clone(), format!("{label}.{n}")),
            })
            .find(|candidate| !kept.asides.contains_key(candidate))
            .ok_or_else(|| io::Error::other("no name left"))?;
        kept.asides.insert(aside, value);
        if how == Aside::Move {
            kept.entries.remove(&name);
        }
        Ok(())
    }

    fn describe(&self, key: &Key) -> String {
        format!("memory:{}", Self::name(key))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::textcmd::tests::Dir;

    /// The profile's files as `Paths` lays them out: the configuration and themes in
    /// one folder, the notes and the saved messages in another.
    fn files_in(dir: &Path) -> FsStorage {
        FsStorage {
            config_file: dir.join("config").join("config.toml"),
            themes_dir: dir.join("config").join("themes"),
            notes_file: dir.join("data").join("notes.json"),
            saved_file: dir.join("data").join("saved.json"),
            recent_emoji_file: dir.join("data").join("recent-emoji.json"),
        }
    }

    /// Notes and recent emoji that are there but cannot be read (too large, not text,
    /// no rights to read them) are set aside as damaged ones are, never taken for
    /// missing: the next save would write over them.
    #[test]
    fn notes_or_recent_emoji_that_cannot_be_read_are_set_aside_not_written_over() {
        use crate::emoji::RecentEmoji;
        use crate::notes::{NOTES_DAMAGED, NoteKind, NoteState, Notes};

        let dir = Dir::new("unread-kept");
        let files = files_in(&dir.0);
        let data = dir.0.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let owner = "@alice:example.org";

        let emoji = data.join("recent-emoji.json");
        let not_text = [0xff_u8, 0xfe, b'{'];
        std::fs::write(&emoji, not_text).unwrap();
        let mut recent = RecentEmoji::load(&files, owner);
        recent.record_unicode("🚀");
        recent.save(&files);
        assert_eq!(
            std::fs::read(data.join("recent-emoji.json.damaged")).unwrap(),
            not_text
        );
        std::fs::File::create(&emoji)
            .unwrap()
            .set_len(crate::emoji::MAX_RECENT_FILE_BYTES + 1)
            .unwrap();
        let mut recent = RecentEmoji::load(&files, owner);
        recent.record_unicode("🚀");
        recent.save(&files);
        assert_eq!(
            std::fs::metadata(data.join("recent-emoji.json.damaged.1"))
                .unwrap()
                .len(),
            crate::emoji::MAX_RECENT_FILE_BYTES + 1
        );

        let notes_file = data.join("notes.json");
        std::fs::write(&notes_file, b"the user's notes").unwrap();
        std::fs::set_permissions(&notes_file, std::fs::Permissions::from_mode(0o000)).unwrap();
        // As root everything can be read: nothing to prove then.
        if std::fs::read(&notes_file).is_err() {
            let mut notes = Notes::default();
            assert_eq!(notes.load(&files, owner), Some(NOTES_DAMAGED));
            notes.set("$new", NoteKind::Transcript, NoteState::Done("new".into()));
            notes.save(&files, owner).unwrap();
            let aside = data.join("notes.json.damaged");
            std::fs::set_permissions(&aside, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(std::fs::read(&aside).unwrap(), b"the user's notes");
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// What every storage does, the files and one without them alike.
    fn keeps_by_key_and_sets_aside(storage: &dyn Storage) {
        let keys = [
            Key::Config,
            Key::Theme("mine".into()),
            Key::Notes,
            Key::Saved,
        ];
        for key in &keys {
            assert_eq!(storage.read(key).unwrap(), None, "{key:?}");
            assert!(!storage.exists(key));
            // Nothing there to remove is fine.
            storage.remove(key, Removal::Value).unwrap();
            storage.write(key, b"first").unwrap();
            assert!(storage.exists(key));
            storage.write(key, b"second").unwrap();
            assert_eq!(storage.read(key).unwrap().as_deref(), Some(&b"second"[..]));
        }
        assert_eq!(storage.list(Listing::Themes).unwrap(), ["mine"]);
        assert_eq!(read_found(storage, &Key::Config).unwrap(), "second");

        // A copy leaves the value; a move takes it; neither goes over an earlier one.
        storage
            .set_aside(&Key::Saved, "before-repair", Aside::Copy)
            .unwrap();
        assert_eq!(
            storage.read(&Key::Saved).unwrap().as_deref(),
            Some(&b"second"[..])
        );
        storage
            .set_aside(&Key::Saved, "damaged", Aside::Move)
            .unwrap();
        assert!(!storage.exists(&Key::Saved));
        assert!(
            storage
                .set_aside(&Key::Saved, "damaged", Aside::Move)
                .is_err()
        );
        for _ in 1..ASIDE_MOST {
            storage.write(&Key::Saved, b"again").unwrap();
            storage
                .set_aside(&Key::Saved, "damaged", Aside::Move)
                .unwrap();
        }
        // No name left: what could not be set aside stays where it is.
        storage.write(&Key::Saved, b"last").unwrap();
        assert!(
            storage
                .set_aside(&Key::Saved, "damaged", Aside::Move)
                .is_err()
        );
        assert!(storage.exists(&Key::Saved));

        // Removing a value takes that alone; removing all, what was set aside too.
        storage
            .remove(&Key::Theme("mine".into()), Removal::Value)
            .unwrap();
        assert!(storage.list(Listing::Themes).unwrap().is_empty());
        // A theme's name may hold a dot: it is listed, and removing all of a theme
        // whose name starts the same leaves it.
        storage.write(&Key::Theme("mine".into()), b"third").unwrap();
        storage
            .write(&Key::Theme("mine.v2".into()), b"other")
            .unwrap();
        let mut themes = storage.list(Listing::Themes).unwrap();
        themes.sort();
        assert_eq!(themes, ["mine", "mine.v2"]);
        storage
            .remove(&Key::Theme("mine".into()), Removal::All)
            .unwrap();
        assert_eq!(storage.list(Listing::Themes).unwrap(), ["mine.v2"]);
        storage
            .remove(&Key::Theme("mine.v2".into()), Removal::Value)
            .unwrap();
        storage.remove(&Key::Saved, Removal::All).unwrap();
        storage.remove(&Key::Notes, Removal::All).unwrap();
        assert!(!storage.exists(&Key::Saved) && !storage.exists(&Key::Notes));
        assert!(storage.exists(&Key::Config));
        assert_eq!(read_found(storage, &Key::Config).unwrap(), "second");
        assert!(read_found(storage, &Key::Notes).is_err());
    }

    #[test]
    fn the_storage_in_memory_keeps_by_key_and_sets_aside_as_the_files_do() {
        let storage = MemStorage::default();
        keeps_by_key_and_sets_aside(&storage);
        assert_eq!(storage.names(), ["config"]);
    }

    #[test]
    fn the_files_keep_by_key_and_set_aside_next_to_where_they_are() {
        let dir = Dir::new("storage-contract");
        let files = files_in(&dir.0);
        // The profile's data folder is made at start (`Paths::create_dirs`).
        std::fs::create_dir_all(dir.0.join("data")).unwrap();
        keeps_by_key_and_sets_aside(&files);
        assert_eq!(names(&dir.0.join("config")), ["config.toml", "themes"]);
        assert!(names(&dir.0.join("data")).is_empty());
    }

    /// The configuration and themes are shared, as readable as the user's umask makes
    /// a new file; the notes, the saved messages and their copies are the user's only.
    /// Each is replaced in one step, through a new file next to it that does not stay.
    #[test]
    fn the_files_are_written_where_and_as_they_always_were() {
        let dir = Dir::new("storage-files");
        let files = files_in(&dir.0);
        std::fs::write(dir.0.join("as-the-umask-has-it"), b"x").unwrap();
        let shared = mode(&dir.0.join("as-the-umask-has-it"));

        // The folder is made where there is none yet.
        files.write(&Key::Config, b"mouse = false\n").unwrap();
        files
            .write(&Key::Theme("mine".into()), b"[palette]\n")
            .unwrap();
        let config = dir.0.join("config");
        assert_eq!(names(&config), ["config.toml", "themes"]);
        assert_eq!(names(&config.join("themes")), ["mine.toml"]);
        assert_eq!(mode(&config.join("config.toml")), shared);
        assert_eq!(mode(&config.join("themes/mine.toml")), shared);
        assert_eq!(
            files.describe(&Key::Config),
            config.join("config.toml").display().to_string()
        );

        std::fs::create_dir_all(dir.0.join("data")).unwrap();
        // What an earlier write left is not written through.
        std::fs::write(dir.0.join("data/saved.json.new"), b"old").unwrap();
        std::fs::write(dir.0.join("data/notes.json.new"), b"old").unwrap();
        std::fs::set_permissions(
            dir.0.join("data/saved.json.new"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        files.write(&Key::Saved, b"{}").unwrap();
        files.write(&Key::RecentEmoji, b"{}").unwrap();
        files.write(&Key::Notes, b"{}").unwrap();
        files
            .set_aside(&Key::Saved, "before-repair", Aside::Copy)
            .unwrap();
        let data = dir.0.join("data");
        assert_eq!(
            names(&data),
            [
                "notes.json",
                "recent-emoji.json",
                "saved.json",
                "saved.json.before-repair"
            ]
        );
        for name in [
            "notes.json",
            "recent-emoji.json",
            "saved.json",
            "saved.json.before-repair",
        ] {
            assert_eq!(mode(&data.join(name)), 0o600, "{name}");
        }

        // Themes are the files ending in `.toml`, by name.
        std::fs::write(config.join("themes/notes.txt"), b"x").unwrap();
        std::fs::write(config.join("themes/other.toml"), b"[palette]\n").unwrap();
        let mut themes = files.list(Listing::Themes).unwrap();
        themes.sort();
        assert_eq!(themes, ["mine", "other"]);
        // No folder of themes: an error, which the app takes for none.
        assert!(FsStorage::default().list(Listing::Themes).is_err());

        // A logout's removal takes the notes' half-written file too, and leaves
        // other files of the profile.
        std::fs::write(data.join("notes.json.new"), b"half").unwrap();
        std::fs::write(data.join("session.json"), b"x").unwrap();
        files.remove(&Key::Notes, Removal::All).unwrap();
        files.remove(&Key::Saved, Removal::All).unwrap();
        files.remove(&Key::RecentEmoji, Removal::All).unwrap();
        assert_eq!(names(&data), ["session.json"]);
    }

    /// Each write has a new file of its own: what lies at the name all writes used to
    /// share (another program's write under way) is neither written into nor taken. A
    /// link to the configuration (home-manager's) is written through and stays a link.
    /// A write that fails leaves no new file behind, and a logout's removal takes what
    /// one cut short left.
    #[test]
    fn a_write_has_a_file_of_its_own_and_leaves_nothing_when_it_fails() {
        let dir = Dir::new("storage-whole");
        let files = files_in(&dir.0);
        let config = dir.0.join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir(config.join("config.toml.new")).unwrap();
        files.write(&Key::Config, b"mouse = false\n").unwrap();
        assert_eq!(
            std::fs::read(config.join("config.toml")).unwrap(),
            b"mouse = false\n"
        );
        assert!(config.join("config.toml.new").is_dir());
        std::fs::remove_dir(config.join("config.toml.new")).unwrap();

        let elsewhere = dir.0.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("real.toml"), b"old\n").unwrap();
        std::fs::remove_file(config.join("config.toml")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("real.toml"), config.join("config.toml"))
            .unwrap();
        let linked = || {
            std::fs::symlink_metadata(config.join("config.toml"))
                .unwrap()
                .file_type()
                .is_symlink()
        };
        files.write(&Key::Config, b"mouse = true\n").unwrap();
        assert!(linked());
        assert_eq!(
            std::fs::read(elsewhere.join("real.toml")).unwrap(),
            b"mouse = true\n"
        );
        assert_eq!(names(&elsewhere), ["real.toml"]);
        // A link to nothing: an error that says so, and the link is left as it is.
        std::fs::remove_file(elsewhere.join("real.toml")).unwrap();
        let err = files.write(&Key::Config, b"x\n").unwrap_err();
        assert!(format!("{err:#}").contains("links to nothing"), "{err:#}");
        assert!(linked());
        std::fs::remove_file(config.join("config.toml")).unwrap();

        // A folder in the file's place: the write fails, and its new file goes again.
        std::fs::create_dir_all(config.join("config.toml/inside")).unwrap();
        assert!(files.write(&Key::Config, b"x\n").is_err());
        assert_eq!(names(&config), ["config.toml"]);
        std::fs::create_dir_all(dir.0.join("data/notes.json/inside")).unwrap();
        assert!(files.write(&Key::Notes, b"{}").is_err());
        assert_eq!(names(&dir.0.join("data")), ["notes.json"]);
        std::fs::remove_dir_all(dir.0.join("data/notes.json")).unwrap();
        std::fs::remove_dir_all(config.join("config.toml")).unwrap();

        for (left, key) in [
            (config.join("config.toml.4242-7.new"), Key::Config),
            (dir.0.join("data/notes.json.4242-7.new"), Key::Notes),
        ] {
            std::fs::write(&left, b"half").unwrap();
            files.remove(&key, Removal::All).unwrap();
            assert!(!left.exists());
        }
        // Not a write's: kept.
        std::fs::write(config.join("config.toml.mine.new"), b"x").unwrap();
        files.remove(&Key::Config, Removal::All).unwrap();
        assert!(config.join("config.toml.mine.new").exists());
    }

    /// Only what a write cut short left goes: files of that very name, of whatever
    /// program, and none this program is writing.
    #[test]
    fn a_sweep_takes_left_halves_only() {
        let dir = Dir::new("storage-sweep");
        let file = dir.0.join("session.json");
        let own = std::process::id();
        let writing = UnderWay::begin();
        let now = format!("session.json.{own}-{}.new", writing.0);
        // The number of a program that surely runs, and of this one from an earlier run.
        let parent = format!("session.json.{}-0.new", std::os::unix::process::parent_id());
        let earlier = format!("session.json.{own}-{}.new", u64::MAX);
        // Of a file beside it, which has a number itself.
        let beside = "session.json.1.4242-7.new";
        for name in [&now, &parent, &earlier, "session.json.4242-7.new", beside] {
            std::fs::write(dir.0.join(name), b"half").unwrap();
        }
        let stays = [
            "other.json.4242-7.new",
            "session.json",
            "session.json..4242-7.new",
            "session.json.1.2.4242-7.new",
            "session.json.4242-.new",
            "session.json.4242-7.new.mine",
            "session.json.4242-7a.new",
            "session.json.mine.4242-7.new",
            "session.json.new",
            "session.jsonx.4242-7.new",
        ];
        for name in stays {
            std::fs::write(dir.0.join(name), b"mine").unwrap();
        }
        std::fs::create_dir(dir.0.join("session.json.4242-8.new")).unwrap();
        std::os::unix::fs::symlink(
            dir.0.join("other.json.4242-7.new"),
            dir.0.join("session.json.4242-9.new"),
        )
        .unwrap();

        remove_written_halves(&file);
        let mut left: Vec<String> = stays.map(str::to_owned).to_vec();
        left.extend([
            now.clone(),
            "session.json.4242-8.new".to_owned(),
            "session.json.4242-9.new".to_owned(),
        ]);
        left.sort();
        assert_eq!(names(&dir.0), left);

        // The write over, its file is a leftover as any other.
        drop(writing);
        remove_written_halves(&file);
        assert!(!dir.0.join(now).exists());
    }

    /// Two programs saving the shared configuration at once (two profiles): the file is
    /// always one of the two whole, and neither save fails.
    #[test]
    fn writes_at_once_leave_one_whole_file() {
        let dir = Dir::new("storage-at-once");
        let files = files_in(&dir.0);
        let writers: Vec<_> = (b'a'..=b'h')
            .map(|letter| {
                let files = files.clone();
                std::thread::spawn(move || {
                    let text = vec![letter; 64 * 1024];
                    (0..40).all(|_| files.write(&Key::Config, &text).is_ok())
                })
            })
            .collect();
        for writer in writers {
            assert!(writer.join().unwrap(), "a save failed");
        }
        let text = std::fs::read(dir.0.join("config/config.toml")).unwrap();
        assert_eq!(text.len(), 64 * 1024);
        assert!(text.iter().all(|&byte| byte == text[0]));
        assert_eq!(names(&dir.0.join("config")), ["config.toml"]);
    }

    #[test]
    fn what_cannot_be_read_says_where_and_neither_debug_output_names_it() {
        let dir = Dir::new("storage-errors");
        let files = files_in(&dir.0);
        // A folder where the configuration should be.
        std::fs::create_dir_all(dir.0.join("config/config.toml")).unwrap();
        let err = files.read(&Key::Config).unwrap_err();
        let shown = format!("{err:#}");
        assert!(shown.starts_with("could not read "), "{shown}");
        assert!(shown.contains("config.toml"), "{shown}");
        // Text that is not UTF-8.
        std::fs::create_dir_all(dir.0.join("config/themes")).unwrap();
        std::fs::write(dir.0.join("config/themes/bad.toml"), [0xff, 0xfe]).unwrap();
        assert!(read_text(&files, &Key::Theme("bad".into())).is_err());
        let storage = MemStorage::default();
        storage.put(&Key::Config, &[0xff]);
        let err = read_text(&storage, &Key::Config).unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "could not read memory:config: stream did not contain valid UTF-8"
        );

        let shown = format!("{files:?} {:?}", Key::Theme("secret-name".into()));
        assert_eq!(shown, "FsStorage Theme(..)");
    }
}
