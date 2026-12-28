use super::super::{
    PENDING_DRAFTS_VERSION, PendingDraftsLoad, load_pending_drafts_for_user, write_pending_drafts,
};
use super::*;
use crate::notify::tests::TempDir;

const ME: &str = "@alice:x";

/// A folder of the test's own, and the drafts file in it.
fn folder(name: &str) -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new(&format!("drafts-limits-{name}"));
    let file = dir.0.join("pending-drafts.json");
    (dir, file)
}

/// A draft in each of as many rooms.
fn drafts(texts: impl IntoIterator<Item = String>) -> PendingDraftsFile {
    let draft = |(n, text)| PendingDraft {
        room_id: format!("!{n:04}:x"),
        thread: None,
        text,
        below_stored: false,
    };
    PendingDraftsFile {
        version: PENDING_DRAFTS_VERSION,
        owner: ME.to_owned(),
        drafts: texts.into_iter().enumerate().map(draft).collect(),
    }
}

/// `n` drafts, each longer than the one before.
fn many(n: usize) -> PendingDraftsFile {
    drafts((0..n).map(|n| format!("{n:04} {}", "x".repeat(n))))
}

/// What a start reads back.
fn read(file: &Path) -> Vec<PendingDraft> {
    match load_pending_drafts_for_user(file, ME) {
        PendingDraftsLoad::Ready(drafts) => drafts,
        other => panic!("not read back: {other:?}"),
    }
}

/// What a file beside `file` holds, as it was written.
fn beside_it(file: &Path, label: &str) -> PendingDraftsFile {
    let beside = file.with_file_name(format!("pending-drafts.json.{label}"));
    serde_json::from_slice(&std::fs::read(beside).unwrap()).unwrap()
}

/// The files in the folder of `file`, by the ends of their names.
fn files(file: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(file.parent().unwrap()).unwrap();
    let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let ends = names.map(|name| name["pending-drafts.json".len()..].to_owned());
    let mut ends: Vec<String> = ends.collect();
    ends.sort();
    ends
}

#[test]
fn three_hundred_drafts_come_back() {
    let (_dir, file) = folder("three-hundred");
    let all = many(300);
    write_pending_drafts(&file, &all);
    assert!(read(&file) == all.drafts, "{}", read(&file).len());
    assert_eq!(files(&file), [""]);
}

#[test]
fn two_mebibytes_of_text_come_back_whole() {
    let (_dir, file) = folder("two-mebibytes");
    let all = drafts(["short".to_owned(), "ä\"\n".repeat(512 * 1024)]);
    assert!(all.drafts[1].text.len() == 2 * 1024 * 1024);
    write_pending_drafts(&file, &all);
    assert!(read(&file) == all.drafts, "{}", read(&file).len());
    assert_eq!(files(&file), [""]);
}

/// The longest are left out, and lie beside the file as they were, for the user only.
#[test]
fn of_too_many_drafts_the_longest_are_in_a_file_beside_it() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, file) = folder("too-many");
    let all = many(MAX_DRAFTS + 10);
    write_pending_drafts(&file, &all);
    assert!(read(&file) == all.drafts[..MAX_DRAFTS]);
    let left_out = beside_it(&file, LEFT_OUT);
    assert!(left_out.drafts == all.drafts[MAX_DRAFTS..] && left_out.owner == ME);
    assert_eq!(files(&file), ["", ".left-out"]);
    let there = file.with_file_name("pending-drafts.json.left-out");
    let mode = std::fs::metadata(there).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// By size too as many as possible are back. And a text that no start could read is left out
/// alone, also if there is no other.
#[test]
fn of_too_long_drafts_as_many_as_fit_come_back() {
    let (_dir, file) = folder("too-long");
    let mebibytes = |n: usize| "x".repeat(n * 1024 * 1024);
    let all = drafts([mebibytes(9), "a word".into(), mebibytes(6), mebibytes(7)]);
    write_pending_drafts(&file, &all);
    assert!(read(&file) == all.drafts[1..]);
    assert!(beside_it(&file, LEFT_OUT).drafts == all.drafts[..1]);

    let (_dir, file) = folder("one-too-long");
    let one = drafts([mebibytes(17)]);
    write_pending_drafts(&file, &one);
    assert_eq!(read(&file), []);
    assert!(beside_it(&file, LEFT_OUT).drafts == one.drafts);
}

/// What is written is as long as a start reads, to the byte.
#[test]
fn a_file_that_is_just_short_enough_is_written_whole() {
    let (_dir, file) = folder("just-short-enough");
    let around = serde_json::to_vec(&drafts([String::new()])).unwrap().len();
    for more in [0, 1] {
        let all = drafts(["x".repeat(MAX_BYTES - around + more)]);
        write_pending_drafts(&file, &all);
        assert_eq!(read(&file).len(), 1 - more);
        assert_eq!(files(&file).len(), 1 + more);
    }
}

/// The commas between the drafts count as well: these two would be one byte too long together.
#[test]
fn drafts_that_fit_but_for_a_comma_are_not_written_together() {
    let (_dir, file) = folder("comma");
    let length = |file: &PendingDraftsFile| serde_json::to_vec(file).unwrap().len();
    let around = length(&drafts([String::new(), String::new()]));
    let long = MAX_BYTES - around + 1 - "a word".len();
    let all = drafts(["a word".into(), "x".repeat(long), "x".repeat(long + 1)]);
    write_pending_drafts(&file, &all);
    assert!(read(&file) == all.drafts[..1]);
    assert!(beside_it(&file, LEFT_OUT).drafts == all.drafts[1..]);
}

/// Nobody asks what is in a file that is far too long, be it a proper one.
#[test]
fn a_file_over_the_limit_is_set_aside_unread() {
    let (_dir, file) = folder("hostile");
    let bytes = serde_json::to_vec(&drafts(["x".repeat(MAX_BYTES)])).unwrap();
    std::fs::write(&file, &bytes).unwrap();
    let loaded = load_pending_drafts_for_user(&file, ME);
    assert_eq!(loaded, PendingDraftsLoad::DamagedSetAside);
    assert_eq!(files(&file), [".damaged"]);
    let aside = file.with_file_name("pending-drafts.json.damaged");
    assert!(std::fs::read(aside).unwrap() == bytes);
}

/// 1.9.4 wrote as many as there were: none of them is cut off, and it happens once.
#[test]
fn a_file_of_an_older_build_with_too_many_drafts_loses_none() {
    let (_dir, file) = folder("older-build");
    let all = many(MAX_DRAFTS + 10);
    std::fs::write(&file, serde_json::to_vec(&all).unwrap()).unwrap();
    for _ in 0..2 {
        assert!(read(&file) == all.drafts[..MAX_DRAFTS]);
        keep_left_out_drafts(&file);
        assert!(beside_it(&file, KEPT).drafts == all.drafts[MAX_DRAFTS..]);
        assert_eq!(files(&file), ["", ".kept"]);
    }
}

/// As the app closes the file may be written twice. What an earlier run left out stays.
#[test]
fn drafts_are_left_out_once_and_over_nothing() {
    let (_dir, file) = folder("twice");
    let all = many(MAX_DRAFTS + 1);
    for _ in 0..2 {
        write_pending_drafts(&file, &all);
        assert_eq!(files(&file), ["", ".left-out"]);
    }
    let others = many(MAX_DRAFTS + 2);
    write_pending_drafts(&file, &others);
    assert_eq!(files(&file), ["", ".left-out", ".left-out.1"]);
    assert!(beside_it(&file, LEFT_OUT).drafts == all.drafts[MAX_DRAFTS..]);
    assert!(beside_it(&file, "left-out.1").drafts == others.drafts[MAX_DRAFTS..]);

    // Both get the name that the user is told, once, and that is not written over either.
    assert!(keep_left_out_drafts(&file) && !keep_left_out_drafts(&file));
    write_pending_drafts(&file, &others);
    assert!(keep_left_out_drafts(&file));
    assert_eq!(files(&file), ["", ".kept", ".kept.1", ".kept.2"]);
    assert!(beside_it(&file, KEPT).drafts == all.drafts[MAX_DRAFTS..]);
}

/// Without a place beside it everything is in the one file, and with too many in there a start
/// sets that aside whole.
#[test]
fn what_cannot_be_left_out_beside_the_file_stays_in_it() {
    let (_dir, file) = folder("no-place");
    let name = beside(&file, LEFT_OUT).unwrap();
    for taken in storage::aside_names(&file, &name) {
        std::fs::write(taken, "another").unwrap();
    }
    let all = serde_json::to_vec(&many(MAX_DRAFTS + 1)).unwrap();
    write_pending_drafts(&file, &many(MAX_DRAFTS + 1));
    assert!(std::fs::read(&file).unwrap() == all);
    let loaded = load_pending_drafts_for_user(&file, ME);
    assert_eq!(loaded, PendingDraftsLoad::DamagedSetAside);
    let aside = file.with_file_name("pending-drafts.json.damaged");
    assert!(std::fs::read(aside).unwrap() == all);
}
