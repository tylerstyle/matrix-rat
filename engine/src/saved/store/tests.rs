//! The list and its file: what is taken and refused, when a reminder is announced, what is written
//! and read again, and what happens to a file that is damaged, another account's or of another
//! version.

use std::path::{Path, PathBuf};

use jiff::Timestamp;

use super::*;
use crate::saved::tests::{ME, at, item, jumpy_zone};
use crate::saved::when::When;
use crate::saved::{Clock, MAX_FILE_BYTES, MAX_ID_BYTES, when_label};
use crate::storage::{FsStorage, Removal};

/// The list in the file `file`, as the app keeps it.
fn kept_in(file: &Path) -> FsStorage {
    FsStorage::default().with_saved(file)
}

const BEFORE_NAME: &str = "saved.json.before-repair";

/// What the user is told the file set aside is called is what it is called.
#[test]
fn the_names_told_are_the_names_of_the_files_set_aside() {
    for (name, label) in [
        (DAMAGED_NAME, DAMAGED_LABEL),
        (OTHER_NAME, OTHER_LABEL),
        (BEFORE_NAME, BEFORE_LABEL),
    ] {
        assert_eq!(name, format!("saved.json.{label}"));
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("matrix-rat-saved-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn times_stored_by_an_earlier_version_show_the_same_wall_times() {
    // Seconds since 1970, as 1.4 wrote them (with chrono), around both changes of the
    // jumpy zone's clocks: 2026-03-29 00:59 and 01:00 UTC, 2026-10-25 00:30 and
    // 01:30 UTC.
    let text = serde_json::json!({
        "version": 1,
        "owner": ME,
        "items": [
            {"room": "!r:example.org", "event": "$spring", "saved_at": 1_774_745_940_i64,
             "remind_at": 1_774_746_000_i64},
            {"room": "!r:example.org", "event": "$autumn", "saved_at": 1_792_888_200_i64,
             "remind_at": 1_792_891_800_i64},
        ],
    })
    .to_string();
    let Parsed::Items(items, 0) = parse(&text, ME) else {
        panic!("the list is read whole");
    };
    // Saturday 2026-10-24, 20:00 on the jumpy zone's clock (18:00 UTC).
    let clock = Clock::Fixed(jumpy_zone().at(Timestamp::from_second(1_792_864_800).unwrap()));
    assert_eq!(clock.now_local(), at(2026, 10, 24, 20, 0));
    let walls: Vec<_> = items
        .iter()
        .map(|item| {
            let saved = clock.local_of(item.saved_at).unwrap();
            let remind = clock.local_of(item.remind_at.unwrap()).unwrap();
            (saved, remind)
        })
        .collect();
    assert_eq!(
        walls,
        [
            // The clocks go forward: 01:59, and a minute later 03:00.
            (at(2026, 3, 29, 1, 59), at(2026, 3, 29, 3, 0)),
            // The clocks go back: 02:30 twice, an hour apart.
            (at(2026, 10, 25, 2, 30), at(2026, 10, 25, 2, 30)),
        ]
    );
    assert_eq!(when_label(walls[1].1, clock.now_local()), "tomorrow 02:30");
    assert_eq!(
        when_label(walls[0].0, clock.now_local()),
        "2026-03-29 01:59"
    );
    // Typed back in, 02:30 that day is the first of the two.
    assert_eq!(
        clock.resolve(When::Wall(at(2026, 10, 25, 2, 30))),
        Ok(1_792_888_200)
    );
}

#[test]
fn the_newest_saved_message_is_first_and_none_is_there_twice() {
    let mut store = SavedStore::default();
    store.add(item("$a", 1)).unwrap();
    store.add(item("$b", 2)).unwrap();
    store.add(item("$a", 3)).unwrap();
    let ids: Vec<&str> = store.items().iter().map(|i| i.event_id.as_str()).collect();
    assert_eq!(ids, ["$b", "$a"]);
    assert!(store.contains("!room:example.org", "$a"));
    assert!(!store.contains("!other:example.org", "$a"));
    assert!(store.remove("!room:example.org", "$a"));
    assert!(!store.remove("!room:example.org", "$a"));
    assert_eq!(store.len(), 1);
}

#[test]
fn a_full_list_takes_no_more_and_says_so() {
    let mut store = SavedStore::default();
    for n in 0..MAX_SAVED {
        store.add(item(&format!("${n}"), n as i64)).unwrap();
    }
    assert_eq!(store.add(item("$more", 9999)), Err(Refused::Full));
    assert_eq!(store.refuses(), Some(Refused::Full));
    assert_eq!(store.len(), MAX_SAVED);
    assert!(Refused::Full.message().contains("500"));
    // One that is saved already is not "more".
    assert_eq!(store.add(item("$3", 9999)), Ok(()));
    assert!(store.remove("!room:example.org", "$3"));
    assert_eq!(store.add(item("$more", 9999)), Ok(()));
}

#[test]
fn a_reminder_is_given_once_when_it_comes_due() {
    let mut store = SavedStore::default();
    store.add(item("$a", 1)).unwrap();
    store.add(item("$b", 2)).unwrap();
    assert!(store.set_reminder("!room:example.org", "$a", Some(2000)));
    assert!(store.set_reminder("!room:example.org", "$b", Some(3000)));
    assert!(!store.set_reminder("!room:example.org", "$none", Some(3000)));
    assert!(store.take_newly_due(1999).is_empty());
    let due = store.take_newly_due(2000);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].event_id, "$a");
    assert!(store.take_newly_due(2500).is_empty());
    assert_eq!(store.due(2500).count(), 1);
    // Both stay due until gone to.
    assert_eq!(store.take_newly_due(3000).len(), 1);
    assert_eq!(store.due(3000).count(), 2);
    assert!(store.visited("!room:example.org", "$a", 3000));
    assert!(!store.visited("!room:example.org", "$a", 3000));
    assert_eq!(store.due(3000).count(), 1);
    assert_eq!(
        store.get("!room:example.org", "$a").unwrap().reminder(3000),
        Reminder::Done(2000)
    );
    // A new time starts afresh.
    assert!(store.set_reminder("!room:example.org", "$a", Some(4000)));
    assert_eq!(
        store.get("!room:example.org", "$a").unwrap().reminder(3000),
        Reminder::Waiting(4000)
    );
    assert_eq!(store.take_newly_due(4000).len(), 1);
    // Taken away: nothing comes due.
    assert!(store.set_reminder("!room:example.org", "$b", None));
    assert_eq!(store.due(9000).count(), 1);
}

#[test]
fn going_to_a_message_whose_reminder_waits_changes_nothing() {
    let mut store = SavedStore::default();
    store.add(item("$a", 1)).unwrap();
    store.set_reminder("!room:example.org", "$a", Some(2000));
    assert!(!store.visited("!room:example.org", "$a", 1000));
    assert_eq!(store.take_newly_due(2000).len(), 1);
}

#[test]
fn the_list_comes_back_from_its_file_which_only_the_user_can_read() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("roundtrip");
    let file = dir.join("saved.json");
    let (mut store, problem) = SavedStore::load(&kept_in(&file), ME, 1000);
    assert_eq!(problem, None);
    assert_eq!(store.len(), 0);
    let mut first = item("$a", 1);
    first.thread = Some("$root".into());
    store.add(first.clone()).unwrap();
    store.add(item("$b", 2)).unwrap();
    store.set_reminder("!room:example.org", "$b", Some(5000));
    store.write(&kept_in(&file)).unwrap();
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(!dir.join("saved.json.new").exists());
    // A second write replaces the first, with the same mode.
    store.write(&kept_in(&file)).unwrap();
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let (back, problem) = SavedStore::load(&kept_in(&file), ME, 1000);
    assert_eq!(problem, None);
    assert_eq!(back.items(), store.items());
    assert_eq!(back.items()[1], first);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_file_holds_ids_and_times_and_nothing_else() {
    let dir = scratch("content");
    let file = dir.join("saved.json");
    let (mut store, _) = SavedStore::load(&kept_in(&file), ME, 0);
    let mut saved = item("$a", 7);
    saved.remind_at = Some(9);
    saved.done = true;
    store.add(saved).unwrap();
    store.write(&kept_in(&file)).unwrap();
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "version": 1,
            "owner": ME,
            "items": [{
                "room": "!room:example.org",
                "event": "$a",
                "saved_at": 7,
                "remind_at": 9,
                "done": true,
            }],
        })
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_file_left_by_an_interrupted_write_does_not_stop_the_next_one() {
    let dir = scratch("leftover");
    let file = dir.join("saved.json");
    std::fs::write(dir.join("saved.json.new"), "half").unwrap();
    let (mut store, _) = SavedStore::load(&kept_in(&file), ME, 0);
    store.add(item("$a", 1)).unwrap();
    store.write(&kept_in(&file)).unwrap();
    let (back, problem) = SavedStore::load(&kept_in(&file), ME, 0);
    assert_eq!((back.len(), problem), (1, None));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_damaged_file_is_put_aside_and_the_list_starts_empty() {
    for (name, content) in [
        ("garbage", "this is not json {".to_owned()),
        ("empty", String::new()),
        ("shape", "[1, 2, 3]".to_owned()),
        ("no-items", r#"{"version": 1}"#.to_owned()),
        (
            "no-version",
            r#"{"owner": "@me:example.org", "items": []}"#.to_owned(),
        ),
        (
            "items-not-a-list",
            r#"{"version": 1, "items": "many"}"#.to_owned(),
        ),
        ("too-large", " ".repeat(MAX_FILE_BYTES as usize + 1)),
    ] {
        let dir = scratch(name);
        let file = dir.join("saved.json");
        std::fs::write(&file, &content).unwrap();
        let (mut store, problem) = SavedStore::load(&kept_in(&file), ME, 0);
        assert_eq!(problem, Some(LoadProblem::Damaged { kept: true }), "{name}");
        assert_eq!(store.len(), 0);
        assert!(!file.exists(), "{name}");
        assert_eq!(
            std::fs::read_to_string(dir.join(DAMAGED_NAME)).unwrap(),
            content
        );
        // The list works from here on.
        store.add(item("$a", 1)).unwrap();
        store.write(&kept_in(&file)).unwrap();
        assert_eq!(SavedStore::load(&kept_in(&file), ME, 0).0.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
    assert!(
        LoadProblem::Damaged { kept: true }
            .message()
            .contains(DAMAGED_NAME)
    );
}

#[test]
fn a_file_that_cannot_be_read_does_not_stop_the_app() {
    let dir = scratch("unreadable");
    // A folder where the file should be.
    let file = dir.join("saved.json");
    std::fs::create_dir_all(&file).unwrap();
    let (mut store, problem) = SavedStore::load(&kept_in(&file), ME, 0);
    assert!(matches!(problem, Some(LoadProblem::Damaged { .. })));
    assert_eq!(store.len(), 0);
    // It was moved out of the way like any other, and the list works.
    store.add(item("$a", 1)).unwrap();
    store.write(&kept_in(&file)).unwrap();
    assert!(file.is_file());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn bad_entries_are_left_out_and_the_good_ones_kept() {
    let dir = scratch("entries");
    let file = dir.join("saved.json");
    let long = "x".repeat(MAX_ID_BYTES + 1);
    let text = serde_json::json!({
        "version": 1,
        "owner": ME,
        "something_new": true,
        "items": [
            {"room": "!r:example.org", "event": "$good", "saved_at": 5, "later": "field"},
            {"room": "!r:example.org", "event": "$good", "saved_at": 6},
            {"room": "!r:example.org", "saved_at": 5},
            {"room": "", "event": "$empty-room", "saved_at": 5},
            {"room": "!r:example.org", "event": long, "saved_at": 5},
            {"room": "!r:example.org", "event": "$negative", "saved_at": -5},
            {"room": "!r:example.org", "event": "$text-time", "saved_at": "noon"},
            {"room": "!r:example.org", "event": "$bad-reminder", "saved_at": 5, "remind_at": -1},
            "not an entry",
            {"room": "!r:example.org", "event": "$also-good", "saved_at": 4, "remind_at": 10},
        ],
    })
    .to_string();
    std::fs::write(&file, text).unwrap();
    let (store, problem) = SavedStore::load(&kept_in(&file), ME, 0);
    assert_eq!(problem, Some(LoadProblem::Skipped(8)));
    let ids: Vec<&str> = store.items().iter().map(|i| i.event_id.as_str()).collect();
    assert_eq!(ids, ["$good", "$also-good"]);
    // The file is not put aside for that.
    assert!(file.exists());
    assert!(LoadProblem::Skipped(8).message().contains('8'));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_file_is_copied_before_the_write_that_drops_what_could_not_be_read() {
    let dir = scratch("repair");
    let file = dir.join("saved.json");
    let text = serde_json::json!({
        "version": 1,
        "owner": ME,
        "items": [
            {"room": "!r:example.org", "event": "$good", "saved_at": 5},
            {"room": "!r:example.org", "event": "$odd", "saved_at": "noon"},
        ],
    })
    .to_string();
    std::fs::write(&file, &text).unwrap();
    let (mut store, problem) = SavedStore::load(&kept_in(&file), ME, 0);
    assert_eq!(problem, Some(LoadProblem::Skipped(1)));
    assert!(!dir.join(BEFORE_NAME).exists());
    store.add(item("$a", 1)).unwrap();
    store.write(&kept_in(&file)).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let copy = dir.join(BEFORE_NAME);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), text);
    assert_eq!(
        std::fs::metadata(&copy).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // Once: the next write copies nothing.
    store.add(item("$b", 2)).unwrap();
    store.write(&kept_in(&file)).unwrap();
    assert!(!dir.join(format!("{BEFORE_NAME}.1")).exists());
    assert_eq!(SavedStore::load(&kept_in(&file), ME, 0).0.len(), 3);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_list_of_another_account_is_put_aside_and_never_shown() {
    for (name, owner) in [
        ("other", serde_json::json!("@other:example.org")),
        ("nobody", serde_json::Value::Null),
    ] {
        let dir = scratch(name);
        let file = dir.join("saved.json");
        let text = serde_json::json!({
            "version": 1,
            "owner": owner,
            "items": [{"room": "!r:example.org", "event": "$theirs", "saved_at": 5, "remind_at": 6}],
        })
        .to_string();
        std::fs::write(&file, &text).unwrap();
        let (mut store, problem) = SavedStore::load(&kept_in(&file), ME, 1000);
        assert_eq!(problem, Some(LoadProblem::OtherAccount { kept: true }));
        assert_eq!(store.len(), 0);
        assert_eq!(store.due(1000).count(), 0);
        assert_eq!(std::fs::read_to_string(dir.join(OTHER_NAME)).unwrap(), text);
        // The list is this account's from here on.
        store.add(item("$mine", 1)).unwrap();
        store.write(&kept_in(&file)).unwrap();
        let (back, problem) = SavedStore::load(&kept_in(&file), ME, 0);
        assert_eq!((back.len(), problem), (1, None));
        let _ = std::fs::remove_dir_all(dir);
    }
    assert!(
        LoadProblem::OtherAccount { kept: true }
            .message()
            .contains(OTHER_NAME)
    );
}

#[test]
fn a_file_of_a_newer_version_stays_untouched_and_the_list_takes_nothing() {
    let dir = scratch("newer");
    let file = dir.join("saved.json");
    // Whatever else it holds, and whoever it names.
    let text = r#"{"version": 2, "owner": "@me:example.org", "entries": {"new": "form"}}"#;
    std::fs::write(&file, text).unwrap();
    let (mut store, problem) = SavedStore::load(&kept_in(&file), ME, 0);
    assert_eq!(problem, Some(LoadProblem::Newer));
    assert_eq!(store.len(), 0);
    assert_eq!(store.add(item("$a", 1)), Err(Refused::Locked));
    assert_eq!(store.refuses(), Some(Refused::Locked));
    store.write(&kept_in(&file)).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    assert!(!LoadProblem::Newer.message().is_empty());
    assert!(!Refused::Locked.message().is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn what_was_put_aside_earlier_is_not_written_over() {
    let dir = scratch("aside-twice");
    let file = dir.join("saved.json");
    for (n, content) in ["first {", "second {", "third {"].iter().enumerate() {
        std::fs::write(&file, content).unwrap();
        let (_, problem) = SavedStore::load(&kept_in(&file), ME, 0);
        assert_eq!(problem, Some(LoadProblem::Damaged { kept: true }), "{n}");
    }
    let read = |name: String| std::fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(read(DAMAGED_NAME.to_owned()), "first {");
    assert_eq!(read(format!("{DAMAGED_NAME}.1")), "second {");
    assert_eq!(read(format!("{DAMAGED_NAME}.2")), "third {");
    // With no name left the file stays, and is not written over.
    for n in 3..crate::storage::ASIDE_MOST {
        std::fs::write(dir.join(format!("{DAMAGED_NAME}.{n}")), "x").unwrap();
    }
    std::fs::write(&file, "last {").unwrap();
    let (mut store, problem) = SavedStore::load(&kept_in(&file), ME, 0);
    assert_eq!(problem, Some(LoadProblem::Damaged { kept: false }));
    assert_eq!(store.add(item("$a", 1)), Err(Refused::Locked));
    store.write(&kept_in(&file)).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "last {");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_logout_removes_the_list_and_all_that_was_put_aside() {
    let dir = scratch("logout");
    let file = dir.join("saved.json");
    for name in [
        "saved.json",
        "saved.json.new",
        DAMAGED_NAME,
        "saved.json.damaged.1",
        OTHER_NAME,
        BEFORE_NAME,
    ] {
        std::fs::write(dir.join(name), "x").unwrap();
    }
    std::fs::write(dir.join("session.json"), "x").unwrap();
    std::fs::write(dir.join("saved.jsonl"), "x").unwrap();
    kept_in(&file).remove(&Key::Saved, Removal::All).unwrap();
    let mut left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["saved.jsonl", "session.json"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_file_with_more_entries_than_the_list_holds_is_cut() {
    let dir = scratch("many");
    let file = dir.join("saved.json");
    let items: Vec<serde_json::Value> = (0..MAX_SAVED + 3)
        .map(|n| serde_json::json!({"room": "!r:example.org", "event": format!("${n}"), "saved_at": n}))
        .collect();
    let text = serde_json::json!({ "version": 1, "owner": ME, "items": items }).to_string();
    std::fs::write(&file, text).unwrap();
    let (store, problem) = SavedStore::load(&kept_in(&file), ME, 0);
    assert_eq!(store.len(), MAX_SAVED);
    assert_eq!(problem, Some(LoadProblem::Skipped(3)));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn reminders_that_came_due_while_the_app_was_away_are_due_and_not_announced_again() {
    let dir = scratch("missed");
    let file = dir.join("saved.json");
    let (mut store, _) = SavedStore::load(&kept_in(&file), ME, 0);
    store.add(item("$missed", 1)).unwrap();
    store.add(item("$later", 2)).unwrap();
    store.add(item("$done", 3)).unwrap();
    store.set_reminder("!room:example.org", "$missed", Some(500));
    store.set_reminder("!room:example.org", "$later", Some(5000));
    store.set_reminder("!room:example.org", "$done", Some(100));
    assert_eq!(store.take_newly_due(100).len(), 1);
    assert!(store.visited("!room:example.org", "$done", 100));
    store.write(&kept_in(&file)).unwrap();

    let (mut back, _) = SavedStore::load(&kept_in(&file), ME, 1000);
    let due: Vec<&str> = back.due(1000).map(|i| i.event_id.as_str()).collect();
    assert_eq!(due, ["$missed"]);
    assert!(back.take_newly_due(1000).is_empty());
    // The one that was not due yet still fires.
    let fired = back.take_newly_due(5000);
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].event_id, "$later");
    let _ = std::fs::remove_dir_all(dir);
}
