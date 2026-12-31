use std::ffi::OsStr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use matrix_sdk::encryption::{KeyExportError, RoomKeyImportError};

use super::{Staging, folder_of, import_error};

fn scratch(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("matrix-rat-keyfile-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// What the SDK does with the path it is given.
fn sdk_writes(staging: &mut Staging, name: &str, bytes: &[u8]) {
    let path = staging.path(OsStr::new(name));
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn a_key_file_is_staged_in_private_and_published_complete() {
    let dir = scratch("publish");
    let target = dir.join("keys.txt");
    let mut staging = Staging::create(&dir).unwrap();
    let mode = |path: &Path| {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
    };
    assert_eq!(mode(&staging.dir) & 0o777, 0o700);
    sdk_writes(&mut staging, "keys.txt", b"keys");
    // Nothing under the wanted name until it is finished.
    assert!(!target.exists());
    staging.publish(&target).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"keys");
    assert_eq!(mode(&target) & 0o777, 0o600);
    drop(staging);
    // The staging folder is gone, and the file has one name.
    assert_eq!(entries(&dir), ["keys.txt"]);
    assert_eq!(std::fs::metadata(&target).unwrap().nlink(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_key_file_never_replaces_anything_and_failures_leave_nothing() {
    let dir = scratch("refuse");
    // An existing file stays as it is.
    let target = dir.join("keys.txt");
    std::fs::write(&target, b"mine").unwrap();
    let mut staging = Staging::create(&dir).unwrap();
    sdk_writes(&mut staging, "keys.txt", b"keys");
    let refused = staging.publish(&target).unwrap_err();
    assert!(refused.contains("exists already"), "{refused}");
    drop(staging);
    assert_eq!(std::fs::read(&target).unwrap(), b"mine");
    assert_eq!(entries(&dir), ["keys.txt"]);

    // A link that points nowhere is not followed, and nothing appears behind it.
    let link = dir.join("link.txt");
    std::os::unix::fs::symlink(dir.join("elsewhere.txt"), &link).unwrap();
    let mut staging = Staging::create(&dir).unwrap();
    sdk_writes(&mut staging, "link.txt", b"keys");
    let refused = staging.publish(&link).unwrap_err();
    assert!(refused.contains("exists already"), "{refused}");
    drop(staging);
    assert!(!dir.join("elsewhere.txt").exists());
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(entries(&dir), ["keys.txt", "link.txt"]);

    // Given up before publishing (the export failed): nothing is left.
    let mut staging = Staging::create(&dir).unwrap();
    sdk_writes(&mut staging, "other.txt", b"half");
    drop(staging);
    assert_eq!(entries(&dir), ["keys.txt", "link.txt"]);
    // Nothing written at all.
    let staging = Staging::create(&dir).unwrap();
    assert!(staging.publish(&dir.join("none.txt")).is_err());
    drop(staging);
    assert_eq!(entries(&dir), ["keys.txt", "link.txt"]);

    // The staging folder swapped for another one: not published, not cleaned out.
    let mut staging = Staging::create(&dir).unwrap();
    sdk_writes(&mut staging, "swapped.txt", b"keys");
    let moved = dir.join("moved-away");
    std::fs::rename(&staging.dir, &moved).unwrap();
    std::fs::create_dir(&staging.dir).unwrap();
    std::fs::write(staging.dir.join("swapped.txt"), b"theirs").unwrap();
    let refused = staging.publish(&dir.join("swapped.txt")).unwrap_err();
    assert!(refused.contains("replaced"), "{refused}");
    let theirs = staging.dir.clone();
    drop(staging);
    assert!(!dir.join("swapped.txt").exists());
    assert_eq!(
        std::fs::read(theirs.join("swapped.txt")).unwrap(),
        b"theirs"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_bare_file_name_means_the_current_folder() {
    assert_eq!(
        folder_of(Path::new("keys.txt").parent().unwrap()),
        Path::new(".")
    );
    assert_eq!(
        folder_of(Path::new("/tmp/keys.txt").parent().unwrap()),
        Path::new("/tmp")
    );
    // And works: staged and published next to where the tests run, then removed.
    let name = format!("matrix-rat-test-keys-{}.txt", std::process::id());
    let target = Path::new(&name);
    let parent = folder_of(target.parent().unwrap());
    let mut staging = Staging::create(parent).unwrap();
    sdk_writes(&mut staging, &name, b"keys");
    staging.publish(target).unwrap();
    drop(staging);
    assert_eq!(std::fs::read(target).unwrap(), b"keys");
    std::fs::remove_file(target).unwrap();
}

#[test]
fn import_errors_are_told_in_plain_words() {
    let wrong = import_error(&RoomKeyImportError::Export(KeyExportError::InvalidMac));
    assert!(wrong.starts_with("Wrong passphrase"), "{wrong}");
    let other = import_error(&RoomKeyImportError::Export(KeyExportError::InvalidHeaders));
    assert!(
        other.starts_with("This is not a key export file"),
        "{other}"
    );
    let missing = import_error(&RoomKeyImportError::Io(std::io::Error::from(
        std::io::ErrorKind::NotFound,
    )));
    assert!(missing.starts_with("Could not read the file"), "{missing}");
}
