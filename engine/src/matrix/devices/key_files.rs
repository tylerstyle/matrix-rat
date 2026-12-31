//! Room keys to and from a file, in the format that Element reads and writes. A new file is written
//! in a folder that nobody else can look into, and appears under its name only when it is complete;
//! it never takes the place of one that is there ([`Staging`]).
//!
//! The terminal's alone: the browser has no files to write the keys into or read them from (phase 2
//! gives it downloads and the file picker), and matrix-sdk has no `export_room_keys` or
//! `import_room_keys` there.

#[cfg(not(target_family = "wasm"))]
use std::ffi::OsStr;
#[cfg(not(target_family = "wasm"))]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(not(target_family = "wasm"))]
use std::path::Path;
use std::path::PathBuf;
#[cfg(not(target_family = "wasm"))]
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicUsize, Ordering};

use matrix_sdk::Client;
#[cfg(not(target_family = "wasm"))]
use matrix_sdk::encryption::{KeyExportError, RoomKeyImportError};
use zeroize::Zeroizing;

/// A folder of our own, next to where a key file is to appear, in which the file is
/// written first. Nobody else can look into it or put anything there (mode 0700), so
/// the SDK, which is given a path and opens it with `File::create`, cannot be made to
/// write through a link or into a file of someone else's making. Removed, with what
/// is in it, when dropped.
#[cfg(not(target_family = "wasm"))]
struct Staging {
    dir: PathBuf,
    /// The folder as we made it, to see that it was not swapped for another.
    made: std::fs::File,
    file: Option<PathBuf>,
}

#[cfg(not(target_family = "wasm"))]
impl Staging {
    fn create(parent: &Path) -> std::io::Result<Self> {
        let mut last = None;
        for attempt in 0..16u32 {
            let nanos = crate::time::SystemTime::now()
                .duration_since(crate::time::UNIX_EPOCH)
                .map_or(0, |since| since.subsec_nanos());
            let dir = parent.join(format!(
                ".matrix-rat-keys-{}-{nanos:09}-{attempt}",
                std::process::id()
            ));
            // Fails if anything is there under that name, a link included.
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {
                    return match std::fs::File::open(&dir) {
                        Ok(made) => Ok(Self {
                            dir,
                            made,
                            file: None,
                        }),
                        Err(err) => {
                            let _ = std::fs::remove_dir(&dir);
                            Err(err)
                        }
                    };
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => last = Some(err),
                Err(err) => return Err(err),
            }
        }
        Err(last.unwrap_or_else(|| std::io::ErrorKind::AlreadyExists.into()))
    }

    /// Where the file is written before it is published.
    fn path(&mut self, name: &OsStr) -> PathBuf {
        let path = self.dir.join(name);
        self.file = Some(path.clone());
        path
    }

    /// The folder is still the one we made: ours, private, and a folder.
    fn intact(&self) -> bool {
        let (Ok(made), Ok(there)) = (self.made.metadata(), std::fs::symlink_metadata(&self.dir))
        else {
            return false;
        };
        there.is_dir()
            && there.dev() == made.dev()
            && there.ino() == made.ino()
            && there.permissions().mode() & 0o077 == 0
    }

    /// Makes the staged file private and durable and gives it its name at `target`
    /// with a hard link: that never follows a link at `target`, fails if anything is
    /// there, and leaves no moment in which `target` holds anything but the finished
    /// file. Where the file system has no hard links nothing is published.
    fn publish(&self, target: &Path) -> Result<(), String> {
        let staged = self
            .file
            .as_deref()
            .ok_or_else(|| "nothing was written".to_owned())?;
        if !self.intact() {
            return Err(
                "The folder the file was being written in was replaced meanwhile. Nothing \
                 was published; export again."
                    .to_owned(),
            );
        }
        let write = |err: std::io::Error| format!("Could not write the file: {err}");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(staged)
            .map_err(write)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(write)?;
        file.sync_all().map_err(write)?;
        match std::fs::hard_link(staged, target) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(
                    "A file with that name exists already. Nothing was written; choose \
                     another name."
                        .to_owned(),
                );
            }
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(libc::EPERM | libc::EOPNOTSUPP | libc::ENOSYS | libc::EMLINK)
                ) =>
            {
                return Err(format!(
                    "That folder's file system cannot give a finished file its name \
                     safely (no hard links: {err}). Nothing was written; choose a folder \
                     on another drive."
                ));
            }
            Err(err) => return Err(write(err)),
        }
        // The new name is in the folder's own data.
        if let Some(parent) = target.parent()
            && let Ok(folder) = std::fs::File::open(folder_of(parent))
        {
            let _ = folder.sync_all();
        }
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for Staging {
    fn drop(&mut self) {
        // Only what is ours: a folder that was swapped is left alone.
        if !self.intact() {
            return;
        }
        if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
        }
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// The folder a path lies in; for a bare file name, the current one.
#[cfg(not(target_family = "wasm"))]
fn folder_of(parent: &Path) -> &Path {
    if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    }
}

/// Writes every message key this device has into a new file at `path`, in the format
/// Element reads and writes, encrypted with `passphrase`. Returns how many.
///
/// `Encryption::export_room_keys` is the only way to the keys that matrix-sdk 0.21.0
/// offers, and it takes a path that it opens itself, later, with `File::create`. So
/// it is given a path inside a [`Staging`] folder, and the result is published under
/// the wanted name only when it is complete.
#[cfg(not(target_family = "wasm"))]
pub(super) async fn export_keys(
    client: &Client,
    path: PathBuf,
    passphrase: Zeroizing<String>,
) -> Result<(usize, PathBuf), String> {
    if passphrase.is_empty() {
        return Err("A passphrase is needed".to_owned());
    }
    let Some(name) = path.file_name().map(ToOwned::to_owned) else {
        return Err("That is not a file name".to_owned());
    };
    let parent = folder_of(path.parent().unwrap_or(Path::new(""))).to_owned();
    let wanted = path.clone();
    let mut staging = on_disk(move || {
        std::fs::create_dir_all(&parent)
            .map_err(|err| format!("Could not create the folder: {err}"))?;
        // Said again, for certain, when the file is published.
        if std::fs::symlink_metadata(&wanted).is_ok() {
            return Err(
                "A file with that name exists already. Nothing was written; choose another \
                 name."
                    .to_owned(),
            );
        }
        Staging::create(&parent).map_err(|err| format!("Could not write in that folder: {err}"))
    })
    .await?;
    let count = Arc::new(AtomicUsize::new(0));
    let counted = count.clone();
    let result = client
        .encryption()
        .export_room_keys(staging.path(&name), &passphrase, move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
            true
        })
        .await;
    drop(passphrase);
    let result = result.map_err(|err| {
        format!(
            "Could not export the keys: {}",
            crate::logsafe::kind(&err).in_words()
        )
    });
    let count = count.load(Ordering::Relaxed);
    let target = path.clone();
    // Whatever came of it, the staging folder is cleared away there too (on drop).
    on_disk(move || {
        result?;
        if count == 0 {
            return Err("This device has no message keys to export yet".to_owned());
        }
        staging.publish(&target)
    })
    .await?;
    Ok((count, path))
}

/// Runs file work on the blocking threads. Making folders, publishing a file and
/// syncing it to the drive can take a while on a slow or network drive, and the
/// worker's loop must not wait for it meanwhile.
#[cfg(not(target_family = "wasm"))]
async fn on_disk<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err("The file could not be handled".to_owned()))
}

#[cfg(not(target_family = "wasm"))]
fn import_error(err: &RoomKeyImportError) -> String {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "foreign matrix_sdk RoomKeyImportError"
    )]
    match err {
        RoomKeyImportError::Export(KeyExportError::InvalidMac) => {
            "Wrong passphrase (or the file is damaged). Nothing was imported.".to_owned()
        }
        RoomKeyImportError::Export(
            KeyExportError::InvalidHeaders
            | KeyExportError::UnsupportedVersion
            | KeyExportError::Decode(_),
        ) => "This is not a key export file. Nothing was imported.".to_owned(),
        RoomKeyImportError::Io(err) | RoomKeyImportError::Export(KeyExportError::Io(err)) => {
            format!("Could not read the file: {err}")
        }
        other => format!(
            "Could not import the keys: {}",
            crate::logsafe::kind(other).in_words()
        ),
    }
}

/// Reads message keys from a file as Element (or [`export_keys`]) writes it. Returns
/// how many were new to this device, and how many the file held.
#[cfg(not(target_family = "wasm"))]
pub(super) async fn import_keys(
    client: &Client,
    path: PathBuf,
    passphrase: Zeroizing<String>,
) -> Result<(usize, usize), String> {
    let file = path.clone();
    on_disk(move || match std::fs::metadata(&file) {
        Ok(meta) if meta.is_file() => Ok(()),
        Ok(_) => Err("That is not a file".to_owned()),
        Err(err) => Err(format!("Could not read the file: {err}")),
    })
    .await?;
    let result = client
        .encryption()
        .import_room_keys(path, &passphrase)
        .await;
    drop(passphrase);
    match result {
        Ok(result) => Ok((result.imported_count, result.total_count)),
        Err(err) => Err(import_error(&err)),
    }
}

#[cfg(target_family = "wasm")]
const NO_KEY_FILES: &str = "Room keys go to and from a file in the terminal app only, for now";

#[cfg(target_family = "wasm")]
pub(super) async fn export_keys(
    _client: &Client,
    _path: PathBuf,
    _passphrase: Zeroizing<String>,
) -> Result<(usize, PathBuf), String> {
    Err(NO_KEY_FILES.to_owned())
}

#[cfg(target_family = "wasm")]
pub(super) async fn import_keys(
    _client: &Client,
    _path: PathBuf,
    _passphrase: Zeroizing<String>,
) -> Result<(usize, usize), String> {
    Err(NO_KEY_FILES.to_owned())
}

#[cfg(test)]
mod tests;
