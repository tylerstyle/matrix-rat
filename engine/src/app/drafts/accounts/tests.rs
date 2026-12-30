use std::path::PathBuf;

use super::super::file::PENDING_DRAFTS_VERSION;
use super::super::{
    PendingDraft, PendingDraftsFile, PendingDraftsLoad, load_pending_drafts_for_user,
    write_pending_drafts,
};
use super::*;
use crate::notify::tests::TempDir;

const ANN: &str = "@ann:x";
const BOB: &str = "@bob:x";
const EVE: &str = "@eve:x";

/// A folder of the test's own, and the drafts file in it.
fn folder(name: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new(&format!("drafts-accounts-{name}"));
    let file = dir.0.join("pending-drafts.json");
    (dir, file)
}

/// One draft of `owner`, as the file holds it.
fn draft_of(owner: &str, text: &str) -> PendingDraftsFile {
    let draft = PendingDraft {
        room_id: "!a:x".to_owned(),
        thread: None,
        text: text.to_owned(),
        below_stored: false,
    };
    PendingDraftsFile {
        version: PENDING_DRAFTS_VERSION,
        owner: owner.to_owned(),
        drafts: vec![draft],
    }
}

/// The app ends with a draft of `owner` that it could not store.
fn write(file: &Path, owner: &str, text: &str) {
    write_pending_drafts(file, &draft_of(owner, text));
}

/// As 1.9.4 writes it: over whatever is there.
fn write_as_before(file: &Path, owner: &str, text: &str) {
    std::fs::write(file, serde_json::to_vec(&draft_of(owner, text)).unwrap()).unwrap();
}

/// What a start with `owner` reads. None if there is nothing for them.
fn read(file: &Path, owner: &str) -> Option<String> {
    match load_pending_drafts_for_user(file, owner) {
        PendingDraftsLoad::Ready(drafts) => Some(drafts[0].text.clone()),
        PendingDraftsLoad::Missing | PendingDraftsLoad::OtherOwner => None,
        other => panic!("not to be read: {other:?}"),
    }
}

fn files(file: &Path) -> usize {
    std::fs::read_dir(file.parent().unwrap()).unwrap().count()
}

/// Ann, Bob, Ann, Bob: each finds their own drafts, and nobody those of the other.
#[test]
fn the_drafts_of_an_account_wait_until_it_is_back() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, file) = folder("wait");
    write(&file, ANN, "of ann");
    assert_eq!(read(&file, BOB), None);
    write(&file, BOB, "of bob");
    for _ in 0..2 {
        assert_eq!(read(&file, ANN).as_deref(), Some("of ann"));
        assert_eq!(read(&file, BOB).as_deref(), Some("of bob"));
    }
    let entries = std::fs::read_dir(file.parent().unwrap()).unwrap();
    let modes = entries.map(|entry| entry.unwrap().metadata().unwrap().permissions().mode());
    assert_eq!(
        modes.map(|mode| mode & 0o777).collect::<Vec<_>>(),
        [0o600; 2]
    );

    // Bob's are stored, and his file goes. Ann's is still there.
    std::fs::remove_file(&file).unwrap();
    assert_eq!(read(&file, BOB), None);
    assert_eq!(read(&file, ANN).as_deref(), Some("of ann"));
    assert_eq!(files(&file), 1);
}

/// The app writes its own file anew as often as it likes: that is no other account's.
#[test]
fn a_file_of_the_same_account_is_written_over() {
    let (_dir, file) = folder("same");
    write(&file, ANN, "first");
    write(&file, ANN, "second");
    assert_eq!(read(&file, ANN).as_deref(), Some("second"));
    assert_eq!(files(&file), 1);
}

/// More than two accounts, and 1.9.4 in between, which knows nothing of the files beside it: they
/// are all still there, also two of one account.
#[test]
fn no_file_beside_it_is_written_over() {
    let (_dir, file) = folder("several");
    write(&file, ANN, "the first of ann");
    write(&file, BOB, "of bob");
    write_as_before(&file, ANN, "the second of ann");
    write(&file, EVE, "of eve");
    assert_eq!(files(&file), 3);

    // One after the other: the first is stored, and at the next start there is the second.
    assert_eq!(read(&file, ANN).as_deref(), Some("the first of ann"));
    std::fs::remove_file(&file).unwrap();
    assert_eq!(read(&file, ANN).as_deref(), Some("the second of ann"));
    assert_eq!(read(&file, EVE).as_deref(), Some("of eve"));
}

/// A file that nobody can read, wholly or in part, or that names nobody, is set aside as such, and
/// the account's own is there at the next start. One of a later version stays where it is.
#[test]
fn only_a_file_that_can_be_read_is_put_aside_for_its_account() {
    let of_nobody = serde_json::to_vec(&draft_of("", "of nobody")).unwrap();
    let broken = br#"{"version":1,"owner":"@bob:x","drafts":[{}]}"#.to_vec();
    for unreadable in [b"{".to_vec(), of_nobody, broken] {
        let (_dir, file) = folder("unreadable");
        write(&file, ANN, "of ann");
        write(&file, BOB, "of bob");
        std::fs::write(&file, unreadable).unwrap();
        let loaded = load_pending_drafts_for_user(&file, ANN);
        assert_eq!(loaded, PendingDraftsLoad::DamagedSetAside);
        assert_eq!(read(&file, ANN).as_deref(), Some("of ann"));
    }

    let (_dir, file) = folder("later");
    write(&file, ANN, "of ann");
    write(&file, BOB, "of bob");
    let later = r#"{"version":99,"owner":"@bob:x","drafts":[]}"#;
    std::fs::write(&file, later).unwrap();
    let loaded = load_pending_drafts_for_user(&file, ANN);
    assert_eq!(loaded, PendingDraftsLoad::Locked);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), later);
}
