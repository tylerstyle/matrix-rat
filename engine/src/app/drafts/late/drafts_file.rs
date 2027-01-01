//! The drafts file of an earlier run is read beside the store: which of the two texts counts, and when
//! the file may go.

use std::time::Duration;

use super::{KEPT, ME, OLD, Run, Store, Way, listed};
use crate::action::{Action, Pane};
use crate::app::drafts::PendingDraft;
use crate::input::KeyCode;
use crate::matrix::MatrixEvent;

/// Quit while the worker is down, before the stored draft came: the file written then says
/// that the text goes below what is stored, and the next start does that.
#[test]
fn a_drafts_file_written_before_the_stored_draft_came_goes_below_it() {
    let mut run = Run::new(false);
    run.crash();
    run.type_text("mine");
    let file = run
        .app
        .take_unsaved_drafts_for_quit()
        .expect("the text is kept");
    let json = serde_json::to_string(&file).expect("it can be written");
    assert!(json.contains("below_stored"), "{json}");
    let drafts: Vec<PendingDraft> =
        serde_json::from_str::<crate::app::drafts::PendingDraftsFile>(&json)
            .expect("and read")
            .drafts;

    // Read before the store has answered, or after.
    for answered in [false, true] {
        let store = Store {
            held: run.store.held.clone(),
            ..Store::default()
        };
        let mut next = Run::on(store, run.scope.clone());
        if answered {
            next.answer();
        }
        assert!(
            next.app
                .restore_and_flush_pending_drafts(ME, drafts.clone())
        );
        next.work();
        assert_eq!(next.held(), format!("{OLD}\n\nmine"), "{answered}");
        next.answer();
        assert_eq!(next.composer(), format!("{OLD}\n\nmine"), "{answered}");
        assert_eq!(next.after_a_restart(), format!("{OLD}\n\nmine"));
    }
}

/// One written with the stored draft in view replaces it, as before, and files of earlier
/// versions, which say nothing, are read so.
#[test]
fn a_drafts_file_written_with_the_stored_draft_in_view_replaces_it() {
    let mut run = Run::new(false);
    run.answer();
    run.crash();
    run.type_text(", longer");
    let file = run
        .app
        .take_unsaved_drafts_for_quit()
        .expect("the text is kept");
    let json = serde_json::to_string(&file).expect("it can be written");
    assert!(!json.contains("below_stored"), "{json}");
    let drafts = serde_json::from_str::<crate::app::drafts::PendingDraftsFile>(&json)
        .expect("and read")
        .drafts;
    let mut next = Run::on(std::mem::take(&mut run.store), run.scope.clone());
    next.app.restore_and_flush_pending_drafts(ME, drafts);
    next.work();
    next.answer();
    let longer = format!("{OLD}, longer");
    assert_eq!(next.composer(), longer);
    assert_eq!(next.after_a_restart(), longer);
}

/// Whatever was done in a conversation before the drafts file was read, what that holds is
/// there after it, above what was written meanwhile, and in the store. What the store held as
/// the file was written gives way to it, whether it came before or not.
#[test]
fn the_text_of_the_drafts_file_is_never_dropped_for_what_was_done_meanwhile() {
    let ways: [Way; 4] = [
        Way {
            does: |run| run.type_text("a new one"),
            written: "a new one",
            sent: &[],
        },
        Way {
            does: |run| {
                run.type_text("hello");
                run.key(KeyCode::Enter);
            },
            written: "",
            sent: &["hello"],
        },
        Way {
            does: |run| {
                run.type_text("x");
                run.key(KeyCode::Backspace);
            },
            written: "",
            sent: &[],
        },
        Way {
            does: |run| {
                run.type_text("/poll Lunch?");
                run.key(KeyCode::Enter);
                run.app.modal = None;
            },
            written: "",
            sent: &[],
        },
    ];
    for way in &ways {
        let left = crate::app::drafts::above(KEPT, way.written);
        for (thread, told, stored) in [
            (false, false, false),
            (false, false, true),
            (false, true, false),
            (true, false, true),
            (true, true, false),
        ] {
            let said = format!("{left:?}, thread: {thread}, told: {told}, stored: {stored}");
            let mut run = Run::new(thread);
            (way.does)(&mut run);
            if stored {
                run.pause();
            }
            if told {
                run.answer();
            }
            run.read_file(KEPT, false);
            assert_eq!(run.composer(), left, "{said}");
            run.work();
            assert_eq!(run.held(), left, "{said}");
            // Told by now, or never: it is an older one.
            run.answer();
            run.pause();
            assert_eq!(run.composer(), left, "{said}");
            assert_eq!(run.held(), left, "{said}");
            assert_eq!(run.sent, way.sent, "{said}");
            assert_eq!(run.after_a_restart(), left, "{said}");

            // The conversation was left before the file was read.
            let mut run = Run::new(thread);
            (way.does)(&mut run);
            run.app.perform(Action::OpenRoom(1));
            run.work();
            run.read_file(KEPT, false);
            run.work();
            assert_eq!(run.composer(), "", "{said}");
            assert_eq!(run.held(), left, "{said}");
            run.app.perform(Action::OpenRoom(0));
            if thread {
                run.app.open_thread(0);
            }
            assert_eq!(run.composer(), left, "{said}");
        }
    }
}

/// What the user had a look at is theirs: it stays below the text of the file.
#[test]
fn a_stored_draft_seen_and_written_on_stays_below_the_text_of_the_drafts_file() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.type_text("!");
    run.read_file("from the file", false);
    let both = format!("from the file\n\n{OLD}!");
    assert_eq!(run.composer(), both);
    run.work();
    assert_eq!(run.held(), both);
    assert_eq!(run.after_a_restart(), both);
}

/// Behind a command or an edit the text of the file waits as a stored draft does; an Enter
/// pressed as it comes sends neither.
#[test]
fn the_text_of_the_drafts_file_is_not_sent_unseen() {
    let mut run = Run::new(false);
    run.type_text("yes");
    run.read_file(KEPT, false);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["yes"]);
    assert_eq!(run.composer(), KEPT);

    // Both came behind a command: the stored one and that of the file.
    let mut run = Run::new(false);
    run.type_text("/poll Lunch?");
    run.answer();
    run.read_file("from the file", false);
    run.pause();
    run.key(KeyCode::Enter);
    run.app.modal = None;
    let both = format!("from the file\n\n{OLD}");
    assert_eq!(run.composer(), both);
    run.key(KeyCode::Enter);
    run.type_text("hi");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["hi"]);
    assert_eq!(run.composer(), both);

    // While an earlier message is changed.
    let mut run = Run::new(false);
    run.type_text("mine");
    run.app.timeline.selected = Some(1);
    run.app.perform(Action::Edit);
    run.type_text(" changed");
    run.read_file(KEPT, false);
    assert_eq!(run.composer(), "line 1 changed");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["line 1 changed"]);
    assert_eq!(run.composer(), format!("{KEPT}\n\nmine"));
    assert_eq!(run.after_a_restart(), format!("{KEPT}\n\nmine"));
}

/// An earlier run stored the text and ended before the file was removed: what the user did
/// with it since stays so. It does not come back, nor stand there twice.
#[test]
fn a_text_that_was_stored_before_does_not_come_back_from_the_drafts_file() {
    for kept in [OLD, "the first part"] {
        for sent in [false, true] {
            let mut run = Run::new(false);
            let stored = match kept {
                OLD => OLD.to_owned(),
                part => format!("{part}\n\n{OLD}"),
            };
            run.store.held.insert(run.scope.clone(), stored.clone());
            run.answer();
            run.pause();
            if sent {
                run.key(KeyCode::Enter);
            } else {
                run.key(KeyCode::Left);
                run.clear();
            }
            run.pause();
            run.read_file(kept, false);
            run.work();
            assert_eq!(run.composer(), "", "{kept}, sent: {sent}");
            assert_eq!(run.held(), "");
            assert!(run.file_goes());

            // Not touched, it is as it was.
            let mut run = Run::new(false);
            run.store.held.insert(run.scope.clone(), stored.clone());
            run.answer();
            run.read_file(kept, false);
            run.work();
            assert_eq!(run.composer(), stored);
            assert_eq!(run.after_a_restart(), stored);
        }
    }
}

/// The user deleted the draft without a connection, and quit: it is gone, and nothing is in
/// the way of what they write now.
#[test]
fn a_draft_deleted_without_a_connection_is_gone_after_the_drafts_file_was_read() {
    for told in [false, true] {
        for written in ["", "mine"] {
            let mut run = Run::new(false);
            run.type_text(written);
            if told {
                run.answer();
            }
            run.read_file("", false);
            run.work();
            run.answer();
            assert_eq!(run.composer(), written, "told: {told}");
            assert_eq!(run.held(), written, "told: {told}");
        }
    }
}

/// The stored draft had not been seen as the file was written: it is above the text of that,
/// and what is written now below both.
#[test]
fn a_text_kept_below_the_stored_draft_goes_between_that_and_what_is_written_now() {
    for told in [false, true] {
        for written in ["", "mine"] {
            let all = crate::app::drafts::above(&format!("{OLD}\n\nkept"), written);
            let mut run = Run::new(false);
            run.type_text(written);
            if told {
                run.answer();
            }
            run.read_file("kept", true);
            run.work();
            assert_eq!(run.held(), all, "told: {told}");
            run.answer();
            assert_eq!(run.composer(), all, "told: {told}");
            assert_eq!(run.after_a_restart(), all, "told: {told}");
        }
    }
}

/// The drafts file goes once the store has said that it holds what was in it, and not
/// before: not while it refuses it, nor as the worker went before it could say so. A quit
/// meanwhile writes the file again, as the drafts are then.
#[test]
fn the_drafts_file_stays_until_the_store_holds_what_was_in_it() {
    let mut run = Run::new(false);
    run.read_file(KEPT, false);
    assert!(!run.file_goes());
    run.work();
    assert!(run.file_goes());
    assert!(!run.file_goes(), "once");
    assert!(run.quit_file().is_none(), "nothing in plain text any more");

    // Refused, and written on: tried again until it is stored.
    let mut run = Run::new(false);
    run.store.full = true;
    run.read_file(KEPT, false);
    run.work();
    run.app.after_a_pause();
    run.type_text("!");
    assert!(!run.file_goes());
    let kept = run.quit_file().expect("it is not in the store");
    assert_eq!((kept.text, kept.below_stored), (format!("{KEPT}!"), false));
    run.pause();
    run.store.full = false;
    run.pause();
    assert_eq!(run.held(), format!("{KEPT}!"));
    assert!(run.file_goes());
    assert!(run.quit_file().is_none());

    // The worker goes before it has stored it: a quit then, or the next worker.
    let mut run = Run::new(false);
    run.type_text("mine");
    run.read_file(KEPT, false);
    let both = format!("{KEPT}\n\nmine");
    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.crash();
    assert_eq!(run.quit_file().expect("it is kept").text, both);
    let mut run = Run::new(false);
    run.type_text("mine");
    run.read_file(KEPT, false);
    run.crash();
    assert!(!run.file_goes());
    run.worker_is_back();
    assert_eq!(run.held(), both);
    assert!(run.file_goes());
    assert_eq!(run.composer(), both);

    // The session has to be confirmed again while the store takes nothing.
    let mut run = Run::new(false);
    run.store.full = true;
    run.read_file(KEPT, false);
    run.work();
    run.app.perform(Action::OpenRoom(1));
    run.work();
    run.store.full = false;
    run.soft_logout();
    assert_eq!(run.held(), KEPT);
    assert!(run.file_goes());
    assert_eq!(run.composer(), KEPT);
}

/// The store takes one draft of the file and refuses the other: only that one stays in it. If
/// the first stayed there too, it would replace what the user made of it since, once this run
/// is killed.
#[test]
fn a_stored_draft_leaves_the_drafts_file_though_another_one_waits() {
    let two = || {
        ["!nowhere:x", "!a:x"].map(|room| PendingDraft {
            room_id: room.to_owned(),
            thread: None,
            text: format!("for {room}"),
            below_stored: false,
        })
    };
    let rooms = |file: Option<crate::app::drafts::PendingDraftsFile>| {
        let drafts = file.expect("it changes").drafts.into_iter();
        drafts.map(|draft| draft.room_id).collect::<Vec<_>>()
    };
    let mut run = Run::new(false);
    let merged = run.app.restore_and_flush_pending_drafts(ME, two().to_vec());
    assert!(merged);
    assert!(run.app.take_pending_drafts_left().is_none());
    run.work();
    assert_eq!(run.held(), "for !a:x");
    assert_eq!(rooms(run.app.take_pending_drafts_left()), ["!nowhere:x"]);
    assert!(run.app.take_pending_drafts_left().is_none(), "once");
    assert_eq!(
        rooms(run.app.take_unsaved_drafts_for_quit()),
        ["!nowhere:x"]
    );

    // Quit with a draft that is only in the file by then: what is stored as the app closes
    // does not take that along.
    let mut run = Run::new(false);
    let merged = run
        .app
        .restore_and_flush_pending_drafts(ME, two()[1..].to_vec());
    assert!(merged);
    run.app.perform(Action::OpenRoom(1));
    run.type_text("typed since");
    run.must_log_in_again();
    let kept = rooms(run.app.take_unsaved_drafts_for_quit());
    assert_eq!(kept, ["!a:x", "!b:x"]);
    run.work();
    assert!(run.app.take_pending_drafts_left().is_none());
}

/// A room the account does not list keeps its text in the file, until it is listed. One that
/// is left takes its draft along, as ever.
#[test]
fn the_drafts_file_keeps_the_text_of_a_room_that_is_not_listed_yet() {
    let listing = |run: &mut Run, rooms: &[&str]| {
        let rooms = rooms.iter().map(|id| listed(id)).collect();
        run.app.on_matrix(MatrixEvent::Rooms(rooms));
    };
    let mut run = Run::new(false);
    listing(&mut run, &["!a:x"]);
    run.scope.0 = "!b:x".to_owned();
    run.store.full = true;
    run.read_file(KEPT, false);
    run.work();
    run.pause();
    assert!(!run.file_goes());
    run.store.full = false;
    listing(&mut run, &["!a:x", "!b:x"]);
    run.work();
    assert_eq!(run.held(), KEPT);
    assert!(run.file_goes());
    run.app.perform(Action::OpenRoom(1));
    assert_eq!(run.composer(), KEPT);

    let refused = || {
        let mut run = Run::new(false);
        run.scope.0 = "!b:x".to_owned();
        run.store.full = true;
        run.read_file(KEPT, false);
        run.work();
        run
    };
    let mut run = refused();
    assert_eq!(run.quit_file().expect("it is kept").text, KEPT);
    let mut run = refused();
    listing(&mut run, &["!a:x"]);
    assert!(run.file_goes());
    assert!(run.quit_file().is_none());
}

/// Quit while the worker is down, with the file read but not merged: what it holds is
/// written back above what this run wrote. Its own draft of a conversation that is not open
/// is in the store since a while, and not written in plain text: the text of the file goes
/// below that one.
#[test]
fn a_quit_without_a_worker_writes_back_what_the_drafts_file_held() {
    let read_while_down = |run: &mut Run, text: &str| {
        let draft = PendingDraft {
            room_id: "!a:x".to_owned(),
            thread: None,
            text: text.to_owned(),
            below_stored: false,
        };
        let merged = run.app.restore_and_flush_pending_drafts(ME, vec![draft]);
        assert!(!merged, "there is no worker");
    };
    let mut run = Run::new(false);
    run.crash();
    read_while_down(&mut run, KEPT);
    run.type_text("mine");
    let kept = run.quit_file().expect("both are kept");
    assert_eq!(kept.text, format!("{KEPT}\n\nmine"));
    assert!(!kept.below_stored, "the older one was in view");

    for elsewhere in [false, true] {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.type_text("!");
        run.pause();
        run.app.perform(Action::OpenRoom(1));
        run.work();
        run.app
            .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
        run.crash();
        if elsewhere {
            run.type_text("elsewhere");
        }
        read_while_down(&mut run, "from the file");
        let kept = run
            .quit_file()
            .expect("it says now that it goes below the stored one");
        assert_eq!(kept.text, "from the file");
        assert!(kept.below_stored);
        let mut next = Run::on(std::mem::take(&mut run.store), run.scope.clone());
        next.read_file(&kept.text, kept.below_stored);
        next.work();
        next.answer();
        assert_eq!(next.composer(), format!("{OLD}!\n\nfrom the file"));
    }

    // Stored before this run, and deleted in it.
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.key(KeyCode::Left);
    run.clear();
    run.pause();
    run.crash();
    read_while_down(&mut run, OLD);
    let kept = run.quit_file();
    assert!(kept.is_none_or(|draft| draft.text.is_empty()));
}

/// A file of 1.9.1 is read as it was meant there, and 1.9.1 reads one of this version, also
/// with what it does not know: it has the text.
#[test]
fn the_drafts_file_is_read_by_the_version_before_and_the_other_way_round() {
    let file = r#"{"version":1,"owner":"@alice:x","drafts":[{"room_id":"!a:x","thread":null,"text":"mine"},{"room_id":"!b:x","thread":"$e0","text":"yours"}]}"#;
    let read: crate::app::drafts::PendingDraftsFile =
        serde_json::from_str(file).expect("it is read");
    assert_eq!(read.version, 1);
    assert_eq!(read.drafts.len(), 2);
    assert!(read.drafts.iter().all(|draft| !draft.below_stored));
    assert_eq!(serde_json::to_string(&read).expect("it is written"), file);

    // The types 1.9.1 reads the file with (`app/drafts.rs`, tag v1.9.1).
    #[derive(serde::Deserialize)]
    struct Draft191 {
        room_id: String,
        thread: Option<String>,
        text: String,
    }
    #[derive(serde::Deserialize)]
    struct File191 {
        version: u32,
        owner: String,
        drafts: Vec<Draft191>,
    }
    let mut run = Run::new(true);
    run.crash();
    run.type_text("mine");
    let file = run.app.take_unsaved_drafts_for_quit().expect("it is kept");
    let json = serde_json::to_string(&file).expect("it is written");
    assert!(json.contains("below_stored"), "{json}");
    let read: File191 = serde_json::from_str(&json).expect("it is read");
    assert_eq!((read.version, read.owner.as_str()), (1, ME));
    let [draft] = &read.drafts[..] else {
        panic!("one draft");
    };
    assert_eq!(draft.room_id, "!a:x");
    assert_eq!(draft.thread.as_deref(), Some("$e0"));
    assert_eq!(draft.text, "mine");
}

#[test]
fn a_text_holds_the_drafts_it_was_put_together_from() {
    use crate::app::drafts::{above, holds};

    assert_eq!(above("a", "b"), "a\n\nb");
    assert_eq!(above("", "b"), "b");
    assert_eq!(above("a", " \n"), "a");
    let all = "one\n\ntwo\n\nthree";
    for part in ["one", "two", "three", "one\n\ntwo", all, " two\n"] {
        assert!(holds(all, part), "{part}");
    }
    for other in ["on", "ne\n\ntwo", "wo", "four", "", "one\ntwo"] {
        assert!(!holds(all, other), "{other}");
    }
    assert!(holds("", ""));
    // Blanks at the ends of a part stay in the whole, and make no difference.
    for (upper, lower) in [
        ("a word ", "mine"),
        ("mine", " a word"),
        ("mine", "a word \n"),
    ] {
        let all = above(upper, lower);
        assert!(holds(&all, upper) && holds(&all, lower), "{all:?}");
        assert!(holds(&all, "a word"), "{all:?}");
        assert!(!holds(&all, "word"), "{all:?}");
    }
    // Nothing is no part of anything, whatever empty lines there are.
    assert!(!holds("a\n\n\n\nb", ""));
}

/// Written before the drafts file was read, and the session has to be confirmed again
/// meanwhile: what the login brings back is the user's own, not a copy of the store. It stays
/// below the text of the file.
#[test]
fn what_was_written_before_the_drafts_file_came_outlives_a_new_login() {
    let both = "from yesterday\n\nwritten today";
    let mut run = Run::new(false);
    run.store.held.clear();
    run.answer();
    run.type_text("written today");
    run.soft_logout();
    assert_eq!(run.composer(), "written today");
    run.read_file("from yesterday", false);
    run.pause();
    assert_eq!(run.composer(), both);
    assert_eq!(run.held(), both);
    assert_eq!(run.after_a_restart(), both);

    // Stored long before that, so that only the store knows it.
    for told in [false, true] {
        let mut run = Run::new(false);
        run.store.held.clear();
        if told {
            run.answer();
        }
        run.type_text("written today");
        run.pause();
        run.app
            .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
        run.soft_logout();
        run.answer();
        run.read_file("from yesterday", false);
        run.pause();
        assert_eq!(run.composer(), both, "told: {told}");
        assert_eq!(run.after_a_restart(), both, "told: {told}");
    }
}

/// A change of the drafts file was due, and the app is quit before it began: what the quit
/// writes is what the file holds from then on. Nor does another account's end change it.
#[test]
fn a_change_of_the_drafts_file_that_was_due_does_not_undo_what_a_quit_wrote() {
    let mut run = Run::new(false);
    run.read_file(KEPT, false);
    run.work();
    run.crash();
    run.app.after_a_pause();
    run.type_text(" and more");
    let kept = run.quit_file().expect("the store has only a part");
    assert_eq!(kept.text, format!("{KEPT} and more"));
    assert!(run.app.take_pending_drafts_left().is_none());

    for refused in [false, true] {
        let mut run = Run::new(false);
        run.store.full = refused;
        run.read_file(KEPT, false);
        run.work();
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        run.app.modal = None;
        let bob = "@bob:x".to_owned();
        run.app.on_matrix(MatrixEvent::LoggedIn { user_id: bob });
        run.app.on_matrix(MatrixEvent::Rooms(vec![listed("!a:x")]));
        run.app.perform(Action::OpenRoom(0));
        run.app.perform(Action::Focus(Pane::Composer));
        run.app.after_a_pause();
        // Bob's worker has stored a draft of his for the same room: Alice's file still waits.
        run.app.take_pending_drafts_left();
        let waits = run.app.offline_drafts.file_waits.len();
        let save = run.app.hand_over_for_test("!a:x", None);
        run.app.on_matrix(MatrixEvent::DraftSaved {
            room_id: "!a:x".to_owned(),
            thread: None,
            save,
        });
        assert_eq!(waits, usize::from(refused));
        assert_eq!(run.app.offline_drafts.file_waits.len(), waits, "{refused}");
        assert!(run.app.take_pending_drafts_left().is_none(), "{refused}");
        run.crash();
        run.type_text("bob's");
        let file = run.app.take_unsaved_drafts_for_quit().expect("bob's");
        assert_eq!(file.owner, "@bob:x");
        assert_eq!(file.drafts.len(), 1);
        assert!(file.drafts[0].text.ends_with("bob's"));
        // (The worker of before says its last.)
        let save = run.app.hand_over_for_test("!a:x", None);
        run.app.on_matrix(MatrixEvent::DraftSaved {
            room_id: "!a:x".to_owned(),
            thread: None,
            save,
        });
        assert!(run.app.take_pending_drafts_left().is_none(), "{refused}");
    }
}

/// The session ends for good while the store is taking what was in the drafts file. What its worker
/// says of that afterwards speaks of a store that is gone: the file keeps the draft until the store
/// of the next login has it.
#[test]
fn what_a_store_that_is_gone_has_taken_does_not_take_it_out_of_the_drafts_file() {
    let mut run = Run::new(false);
    run.read_file(KEPT, false);
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.work();
    assert_eq!(run.held(), KEPT, "it was on its way");
    let file = run.app.take_pending_drafts_left();
    let file = file.expect("its draft goes below what the next store has");
    let kept: Vec<_> = file.drafts.iter().map(|it| it.text.as_str()).collect();
    assert_eq!(kept, [KEPT]);

    run.app.modal = None;
    run.store.held.clear();
    run.store.first.clear();
    run.log_in();
    run.work();
    assert_eq!((run.composer(), run.held()), (KEPT, KEPT));
    let left = run.app.take_pending_drafts_left();
    assert!(left.is_some_and(|file| file.drafts.is_empty()));
}

/// Nothing is written down for a thread whose room is not listed, or that has no draft.
#[test]
fn a_thread_without_a_draft_gets_no_empty_one_from_the_drafts_file() {
    let mut run = Run::new(false);
    let nowhere = ("!nowhere:x".to_owned(), Some("$e0".to_owned()));
    assert!(run.app.waiting_text(&nowhere).is_none());
    let thread = ("!b:x".to_owned(), Some("$e0".to_owned()));
    assert_eq!(run.app.take_untouched(&nowhere, false), "");
    assert_eq!(run.app.take_untouched(&thread, false), "");
    assert!(run.app.threads.drafts.is_empty());
}

/// The drafts file was read while there was no worker, and the app is quit right after that
/// is back, with a store that takes nothing: both what was in the file and what was written
/// are in it afterwards.
#[test]
fn a_quit_right_after_the_worker_is_back_loses_nothing_of_the_drafts_file() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.crash();
    let draft = || PendingDraft {
        room_id: "!b:x".to_owned(),
        thread: None,
        text: "from the file".to_owned(),
        below_stored: false,
    };
    let merged = run.app.restore_and_flush_pending_drafts(ME, vec![draft()]);
    assert!(!merged, "there is no worker");
    run.type_text("!");
    run.store.full = true;
    run.worker_is_back();
    let mut texts = Vec::new();
    let mut now = |file: Option<crate::app::drafts::PendingDraftsFile>| {
        if let Some(file) = file {
            texts = file.drafts.into_iter().map(|draft| draft.text).collect();
        }
    };
    // (As `PendingDraftsIo::finish_at_quit` does.)
    if run.app.pending_drafts_to_read_before_quit().is_some() {
        run.app.keep_unmerged_pending_drafts(ME, vec![draft()]);
    }
    now(run.app.take_unsaved_drafts_for_quit());
    run.app.shut_down_worker();
    run.work();
    now(run.app.take_pending_drafts_at_close());
    texts.sort();
    assert_eq!(texts, ["from the file".to_owned(), format!("{OLD}!")]);
}

/// Written on in the stored draft and put right again, it is as it came: the text of the
/// drafts file replaces it, and does not stand above it.
#[test]
fn a_stored_draft_put_right_again_is_replaced_by_the_text_of_the_drafts_file() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.type_text("x");
    run.pause();
    run.key(KeyCode::Backspace);
    run.pause();
    assert_eq!(run.held(), OLD);
    run.read_file("from the file", false);
    assert_eq!(run.composer(), "from the file");
    run.work();
    assert_eq!(run.after_a_restart(), "from the file");
}

/// The app is closed without a worker, before the drafts file was read. This run has stored a
/// newer draft a while ago, and has nothing to write: the file does not stay as it was, or
/// the next start would put its text in the place of that, or above it.
#[test]
fn a_drafts_file_that_a_quit_has_read_is_written_anew_or_goes() {
    for (file, below_stored) in [("", false), (OLD, false), (OLD, true), ("", true)] {
        for logged_out in [false, true] {
            let why = format!("{file:?}, below: {below_stored}, logged out: {logged_out}");
            let mut run = Run::new(false);
            run.answer();
            run.pause();
            run.clear();
            run.type_text("the new draft");
            run.pause();
            assert_eq!(run.held(), "the new draft", "{why}");
            run.app.perform(Action::OpenRoom(1));
            run.app
                .age_sent_draft_for_test("!a:x", Duration::from_secs(11));
            match logged_out {
                true => run.must_log_in_again(),
                false => run.crash(),
            }
            let left = run.quit_before_the_file_is_read(&[(file, below_stored)]);
            assert_eq!(left, [], "{why}");
            let mut next = Run::on(std::mem::take(&mut run.store), run.scope.clone());
            next.answer();
            assert_eq!(next.composer(), "the new draft", "{why}");
        }
    }

    // What this run knows nothing of is in it afterwards.
    let mut run = Run::new(false);
    run.crash();
    let left = run.quit_before_the_file_is_read(&[(KEPT, true)]);
    assert_eq!(left, [(KEPT.to_owned(), true)]);

    // A file that is left alone is neither.
    let mut run = Run::new(false);
    run.crash();
    run.app.mark_pending_drafts_file_locked();
    assert!(run.app.pending_drafts_to_read_before_quit().is_none());
    assert!(run.app.take_unsaved_drafts_for_quit().is_none());
    assert!(run.app.take_pending_drafts_at_close().is_none());
}

/// The file of one account was to be changed as its session ended for good, and another
/// account finds one there that is left alone (of a newer version, or it cannot be read).
#[test]
fn a_drafts_file_that_is_left_alone_is_not_changed_for_the_account_before() {
    let mut run = Run::new(false);
    run.read_file(KEPT, false);
    run.work();
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.app.modal = None;
    let bob = "@bob:x".to_owned();
    run.app.on_matrix(MatrixEvent::LoggedIn { user_id: bob });
    run.app.mark_pending_drafts_file_locked();
    assert!(run.app.take_pending_drafts_left().is_none());
    run.app.clear_pending_drafts_file_locked();
    assert!(run.app.take_pending_drafts_at_close().is_none());
}

/// The same, and another account has a session in between. It changes nothing in what the first
/// one was told, whose drafts file is still to be read when it is back: what the user made of the
/// draft takes its place, or the draft goes if they had deleted it.
#[test]
fn what_an_account_was_told_is_known_after_a_session_of_another_one() {
    for (file, quits) in [
        (KEPT, false),
        (KEPT, true),
        ("another draft", false),
        ("another draft", true),
        ("", false),
        ("", true),
    ] {
        let mut run = super::another_room();
        run.app.perform(Action::OpenRoom(1));
        run.answer();
        run.pause();
        assert_eq!(run.composer(), OLD);
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        run.app.modal = None;
        run.app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@bob:x".to_owned(),
        });
        run.new_device();
        assert_eq!(run.held(), OLD);
        if quits {
            run.must_log_in_again();
            let left = run.quit_before_the_file_is_read(&[(file, false)]);
            assert_eq!(left, [(file.to_owned(), false)]);
        } else {
            run.read_file(file, false);
            run.work();
            assert_eq!(run.held(), file);
        }
    }
}

/// What came back in a new session stands above the draft there was, and the user deletes it all.
/// That session ends for good as well, and only then the drafts file is read. The text there
/// replaces the draft there was, and nothing of what was deleted comes back above it: nor does it
/// if that is all the file has.
#[test]
fn what_was_deleted_in_a_session_that_ended_does_not_come_back_with_the_drafts_file() {
    for (file, is_left) in [(KEPT, KEPT), ("it waited", ""), (OLD, "")] {
        for (stored, quits) in [(false, false), (false, true), (true, false), (true, true)] {
            let why = format!("{file:?}, stored: {stored}, quits: {quits}");
            let mut run = super::another_room();
            run.app.perform(Action::OpenRoom(1));
            run.answer();
            run.pause();
            assert_eq!(run.composer(), OLD, "{why}");
            run.new_device_with("it waited");
            run.app.perform(Action::OpenRoom(1));
            run.answer();
            // (They have a look at it first.)
            run.pause();
            assert_eq!(run.composer(), format!("it waited\n\n{OLD}"), "{why}");
            run.clear();
            if stored {
                run.pause();
                assert_eq!(run.held(), "", "{why}");
            }
            run.new_device();
            assert_eq!(run.held(), "", "{why}");
            if quits {
                run.must_log_in_again();
                let left = run.quit_before_the_file_is_read(&[(file, false)]);
                let left = left.into_iter().map(|(text, _)| text);
                assert_eq!(left.collect::<String>(), is_left, "{why}");
            } else {
                run.read_file(file, false);
                run.work();
                assert_eq!(run.held(), is_left, "{why}");
            }
        }
    }
}

/// The user writes the last of a stored draft once more before that is told. Then they see all of it,
/// and delete it. An earlier run has left more than they wrote of it in the drafts file, which is read
/// only now, or at a quit: that does not come back, either.
#[test]
fn a_draft_written_again_and_deleted_does_not_come_back_with_the_drafts_file() {
    let again = "more\n\nand the last";
    for (file, is_left) in [(again, ""), ("another draft", "another draft")] {
        for quits in [false, true] {
            let mut run = super::another_room();
            let all = format!("{OLD}\n\n{again}");
            run.store.held.insert(run.scope.clone(), all.clone());
            run.app.perform(Action::OpenRoom(1));
            run.app.perform(Action::Focus(Pane::Composer));
            run.type_text("and the last");
            run.app.perform(Action::OpenRoom(0));
            run.work();
            run.app.perform(Action::OpenRoom(1));
            run.answer();
            run.pause();
            assert_eq!((run.composer(), run.held()), (&*all, &*all));
            run.app.perform(Action::Focus(Pane::Composer));
            run.clear();
            run.pause();
            assert_eq!((run.composer(), run.held()), ("", ""));
            if quits {
                run.must_log_in_again();
                let left = run.quit_before_the_file_is_read(&[(file, true)]);
                let left = left.into_iter().map(|(text, _)| text);
                assert_eq!(left.collect::<String>(), is_left);
            } else {
                run.read_file(file, true);
                run.work();
                assert_eq!(run.held(), is_left);
            }
        }
    }
}

/// The stored draft went on to the next session, with what had waited above it. Before that is told
/// the user types something there, and takes it back; and that session ends for good as well. They
/// have deleted nothing by that: the text of the drafts file still takes the place of the draft there
/// was, and only what had waited stays above it.
#[test]
fn what_was_typed_and_taken_back_before_the_store_told_deletes_nothing() {
    let next_session = |run: &mut Run, held: &str| {
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        run.app.modal = None;
        run.app.on_matrix(MatrixEvent::DraftsKept {
            user_id: ME.to_owned(),
            places: vec![run.scope.clone()],
            noted: false,
        });
        run.work();
        run.store.held = [(run.scope.clone(), held.to_owned())].into();
        run.store.first.clear();
        run.app.on_matrix(MatrixEvent::DraftsCameBack {
            places: Some(vec![run.scope.clone()]),
            note: None,
        });
        run.log_in();
        run.work();
        run.app.perform(Action::OpenRoom(1));
    };
    for typed in [false, true] {
        let mut run = super::another_room();
        run.app.perform(Action::OpenRoom(1));
        run.answer();
        run.pause();
        assert_eq!(run.composer(), OLD, "{typed}");
        let both = format!("it waited\n\n{OLD}");
        next_session(&mut run, &both);
        assert_eq!(run.composer(), "", "{typed}");
        if typed {
            run.app.perform(Action::Focus(Pane::Composer));
            run.type_text("x");
            // (It is stored as they go elsewhere.)
            run.app.perform(Action::OpenRoom(0));
            run.work();
            assert_eq!(run.held(), format!("{both}\n\nx"));
            run.app.perform(Action::OpenRoom(1));
            run.app.perform(Action::Focus(Pane::Composer));
            run.take_back(1);
            assert_eq!(run.composer(), "");
        }
        next_session(&mut run, &both);
        run.answer();
        run.pause();
        assert_eq!(run.composer(), both, "{typed}");
        run.read_file(KEPT, false);
        run.work();
        assert_eq!(run.held(), format!("it waited\n\n{KEPT}"), "{typed}");
    }
}

/// The drafts file of one account is read, and its session ends for good; so does that of a second
/// one, before its file is read. Then the first is here again, and a draft of it is told of which
/// the user has just written the last again. The second has the same words in its file, for the same
/// room: they are its own draft still.
#[test]
fn what_one_account_is_told_says_nothing_of_the_drafts_file_of_another() {
    const BOB: &str = "@bob:x";
    let ends = |run: &mut Run| {
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        run.app.modal = None;
        run.store = Store::default();
    };
    let bob_logs_in = |run: &mut Run| {
        run.app.on_matrix(MatrixEvent::LoggedIn {
            user_id: BOB.to_owned(),
        });
        let rooms = vec![listed("!a:x"), listed("!b:x")];
        run.app.on_matrix(MatrixEvent::Rooms(rooms));
    };
    let mut run = Run::not_logged_in(Store::default(), ("!b:x".to_owned(), None));
    bob_logs_in(&mut run);
    assert!(run.app.restore_and_flush_pending_drafts(BOB, Vec::new()));
    ends(&mut run);
    run.log_in();
    ends(&mut run);

    bob_logs_in(&mut run);
    let his = format!("{OLD}\n\nand the last");
    run.store.held.insert(run.scope.clone(), his.clone());
    run.app.perform(Action::OpenRoom(1));
    run.app.perform(Action::Focus(Pane::Composer));
    run.type_text("and the last");
    run.app.perform(Action::OpenRoom(0));
    run.work();
    run.app.perform(Action::OpenRoom(1));
    run.answer();
    run.pause();
    assert_eq!((run.composer(), run.held()), (&*his, &*his));
    ends(&mut run);

    run.log_in();
    run.read_file("and the last", false);
    run.work();
    assert_eq!(run.held(), "and the last");
}

/// The drafts file is looked for, and the session ends for good; another account logs in before
/// the answer comes. That there is none for the first says nothing of the file of the second:
/// it is still to be read, and what was stored as its session began is known until then.
#[test]
fn that_one_account_has_no_drafts_file_says_nothing_of_the_next() {
    const BOB: &str = "@bob:x";
    let mut run = Run::new(false);
    assert_eq!(run.app.take_pending_drafts_load_user().as_deref(), Some(ME));
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.app.modal = None;
    run.app.on_matrix(MatrixEvent::DraftsCameBack {
        places: Some(vec![run.scope.clone()]),
        note: None,
    });
    run.app.on_matrix(MatrixEvent::LoggedIn {
        user_id: BOB.to_owned(),
    });
    run.app
        .on_matrix(MatrixEvent::Rooms(vec![listed("!a:x"), listed("!b:x")]));
    run.app.perform(Action::OpenRoom(0));
    run.answer();
    run.pause();
    run.type_text("!");
    run.pause();

    run.app.no_pending_drafts_file(ME);
    assert!(!run.app.offline_drafts.file_is_settled());
    let to_read = run.app.pending_drafts_to_read_before_quit();
    assert_eq!(to_read.as_deref(), Some(BOB));
    // An earlier run was killed after it had stored this, before it could remove the file.
    let draft = PendingDraft {
        room_id: run.scope.0.clone(),
        thread: None,
        text: OLD.to_owned(),
        below_stored: false,
    };
    assert!(
        run.app
            .restore_and_flush_pending_drafts(BOB, vec![draft.clone()])
    );
    run.pause();
    assert_eq!(run.composer(), format!("{OLD}!"));
    assert_eq!(run.held(), format!("{OLD}!"));

    // His own answer settles it.
    let mut run = Run::new(false);
    assert!(!run.app.offline_drafts.file_is_settled());
    run.app.no_pending_drafts_file(ME);
    assert!(run.app.offline_drafts.file_is_settled());
    assert!(run.app.pending_drafts_to_read_before_quit().is_none());
}

/// Nobody has touched the stored draft that the text of the drafts file is to replace: so it
/// is also after a new login, whether its room is listed by then or not, and at a quit.
#[test]
fn an_untouched_draft_is_replaced_by_the_drafts_file_also_after_a_new_login() {
    let ended = || {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        run.app.modal = None;
        run.store.held.clear();
        run.store.first.clear();
        run
    };
    let mut run = ended();
    run.log_in();
    run.work();
    run.read_file(KEPT, false);
    run.work();
    assert_eq!((run.composer(), run.held()), (KEPT, KEPT));

    let mut run = ended();
    let left = run.quit_before_the_file_is_read(&[(KEPT, false)]);
    // (The next login has a new store, of which the file knows nothing.)
    assert_eq!(left, [(KEPT.to_owned(), true)]);

    // The new store has it since a while, and the session has ended once more. (Where it cannot
    // say what came back, and has not told it, that may be anything.)
    for file in [KEPT, "another draft", ""] {
        for (told, says_where) in [(false, true), (false, false), (true, true), (true, false)] {
            let mut run = ended();
            if !says_where {
                run.app.on_matrix(MatrixEvent::DraftsCameBack {
                    places: None,
                    note: None,
                });
            }
            run.log_in();
            run.work();
            assert_eq!(run.held(), OLD);
            if told {
                run.answer();
            }
            run.app
                .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
            run.must_log_in_again();
            let left = run.quit_before_the_file_is_read(&[(file, false)]);
            let case = format!("{file:?} {told} {says_where}");
            assert_eq!(left, [(file.to_owned(), !told && !says_where)], "{case}");
        }
    }

    for refused in [false, true] {
        let mut run = ended();
        run.store.full = refused;
        run.app
            .on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
        run.work();
        run.read_file(KEPT, false);
        run.store.full = false;
        run.app
            .on_matrix(MatrixEvent::Rooms(vec![listed("!a:x"), listed("!b:x")]));
        run.pause();
        assert_eq!((run.composer(), run.held()), (KEPT, KEPT), "{refused}");
    }
}

/// Two drafts wait for their rooms to be listed, and one of them is: the other one waits on.
#[test]
fn a_draft_waits_for_its_room_also_as_another_one_is_put_back() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.type_text("!");
    run.app.perform(Action::OpenRoom(1));
    run.type_text("for b");
    run.pause();
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.app.modal = None;
    // (The client does not know the rooms yet, and so the store takes nothing for them.)
    run.store = Store {
        full: true,
        ..Store::default()
    };
    run.app
        .on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
    run.work();
    run.store.full = false;
    run.app.on_matrix(MatrixEvent::Rooms(vec![listed("!a:x")]));
    run.app
        .on_matrix(MatrixEvent::Rooms(vec![listed("!a:x"), listed("!b:x")]));
    run.work();
    assert_eq!(run.held(), format!("{OLD}!"));
    assert_eq!(run.store.held(&("!b:x".to_owned(), None)), "for b");
}

/// Two drafts of a conversation, of which the user has not touched the older one: the text of
/// the drafts file goes below it, whether the file is merged or a quit writes it anew.
#[test]
fn a_quit_puts_the_text_of_the_drafts_file_where_merging_it_does() {
    let ended = || {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        run.app.modal = None;
        run.store.held.clear();
        run.store.first.clear();
        run
    };
    let both = format!("{OLD}\n\nof the file");
    let mut run = ended();
    run.log_in();
    run.work();
    run.read_file("of the file", true);
    run.work();
    assert_eq!((run.composer(), run.held()), (&*both, &*both));

    let left = ended().quit_before_the_file_is_read(&[("of the file", true)]);
    assert_eq!(left, [(both, true)]);
}

/// The user writes before the store has told its draft, and the session ends. Its store gets what
/// they wrote, below the other, and nobody can say so any more. After the login it tells both. The
/// drafts file, which is read only now, speaks of the draft from before: what the user has written
/// in this run stays, also where that was deleted.
#[test]
fn the_drafts_file_replaces_nothing_that_was_written_in_this_run() {
    for thread in [false, true] {
        for (of_the_file, quits) in [("", false), ("", true), (KEPT, false), (KEPT, true)] {
            let case = format!("{thread} {of_the_file:?} {quits}");
            let mut run = Run::new(thread);
            run.crash();
            run.type_text("new");
            run.session_ends_without_an_answer();
            run.answer();
            assert_eq!(run.composer(), format!("{OLD}\n\nnew"), "{case}");
            let now = crate::app::drafts::above(of_the_file, "new");
            if quits {
                // (There is a worker: the file's goes to that.)
                let left = run.quit_before_the_file_is_read(&[(of_the_file, false)]);
                assert_eq!(left, [(now.clone(), false)], "{case}");
            } else {
                run.read_file(of_the_file, false);
                run.pause();
                assert_eq!(run.composer(), now, "{case}");
            }
            assert_eq!(run.after_a_restart(), now, "{case}");
        }
    }
}

/// The session ended for good, and nothing waited in its store. So the new one has only what this
/// run put there itself: the draft as the first one told it. The drafts file has a newer version of
/// that, or another text in its place, and that is the only one then, though nobody has opened the
/// conversation since the login.
#[test]
fn a_draft_that_this_run_put_into_a_new_store_gives_way_to_the_drafts_file() {
    let another = "another draft";
    for (file, quits) in [
        (KEPT, false),
        (KEPT, true),
        (another, false),
        (another, true),
    ] {
        let mut run = super::another_room();
        run.app.perform(Action::OpenRoom(1));
        run.answer();
        run.pause();
        assert_eq!(run.composer(), OLD);
        run.new_device();
        assert_eq!(run.app.open_room_id(), Some("!a:x"));
        assert_eq!(run.held(), OLD);
        if quits {
            run.must_log_in_again();
            let left = run.quit_before_the_file_is_read(&[(file, false)]);
            assert_eq!(left, [(file.to_owned(), false)]);
        } else {
            run.read_file(file, false);
            run.work();
            assert_eq!(run.held(), file);
        }
    }
    // That session ends as well. The next one tells it all, and nobody knows any more that this
    // run has written it there.
    for (file, quits) in [
        (KEPT, false),
        (KEPT, true),
        (another, false),
        (another, true),
    ] {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.new_device();
        run.must_log_in_again();
        run.keeps_the_last();
        run.log_in();
        run.work();
        run.answer();
        run.pause();
        assert_eq!((run.composer(), run.held()), (OLD, OLD));
        if quits {
            run.must_log_in_again();
            let left = run.quit_before_the_file_is_read(&[(file, false)]);
            assert_eq!(left, [(file.to_owned(), false)]);
        } else {
            run.read_file(file, false);
            run.pause();
            assert_eq!((run.composer(), run.held()), (file, file));
        }
    }
    // Where the store cannot say what it got, there may be something above it.
    let mut run = super::another_room();
    run.app.perform(Action::OpenRoom(1));
    run.answer();
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.app.modal = None;
    run.store.first.clear();
    run.store.held.insert(run.scope.clone(), "above".to_owned());
    run.app.on_matrix(MatrixEvent::DraftsCameBack {
        places: None,
        note: None,
    });
    run.log_in();
    run.work();
    run.read_file(KEPT, false);
    run.work();
    assert!(run.held().starts_with("above\n\n"), "{}", run.held());
}
