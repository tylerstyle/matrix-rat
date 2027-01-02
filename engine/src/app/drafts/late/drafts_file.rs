//! The drafts file of an earlier run is read as the app starts, and the store tells its drafts after
//! that: which of the two texts counts, and when the file may go.

use std::time::Duration;

use super::{KEPT, ME, OLD, Run, Store, Way, listed};
use crate::action::{Action, Pane};
use crate::app::drafts::{PendingDraft, PendingDraftsLoad};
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
    let file: Vec<(&str, bool)> = drafts
        .iter()
        .map(|it| (&*it.text, it.below_stored))
        .collect();
    let mut next = Run::with_file(std::mem::take(&mut run.store), run.scope.clone(), &file);
    next.work();
    assert_eq!(next.held(), format!("{OLD}\n\nmine"));
    next.answer();
    assert_eq!(next.composer(), format!("{OLD}\n\nmine"));
    assert_eq!(next.after_a_restart(), format!("{OLD}\n\nmine"));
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
    let file: Vec<(&str, bool)> = drafts
        .iter()
        .map(|it| (&*it.text, it.below_stored))
        .collect();
    let mut next = Run::with_file(std::mem::take(&mut run.store), run.scope.clone(), &file);
    next.work();
    next.answer();
    let longer = format!("{OLD}, longer");
    assert_eq!(next.composer(), longer);
    assert_eq!(next.after_a_restart(), longer);
}

/// The text of the drafts file is there as the app starts, in the place of the stored one. What the
/// user does with it counts, whether the store has told its older draft by then or not: that one does
/// not come back.
#[test]
fn what_the_user_does_with_the_text_of_the_drafts_file_counts() {
    let way = |does, written, sent| Way {
        does,
        written,
        sent,
    };
    let ways = [
        ("nothing", way(|_| {}, KEPT, &[])),
        (
            "writes on",
            way(|run| run.type_text("!"), "the old draft, and more!", &[]),
        ),
        ("sends it", way(|run| run.key(KeyCode::Enter), "", &[KEPT])),
        ("deletes it", way(Run::clear, "", &[])),
    ];
    for thread in [false, true] {
        for told_first in [false, true] {
            for (what, way) in &ways {
                let said = format!("{what}, thread: {thread}, told first: {told_first}");
                let scope = ("!a:x".to_owned(), thread.then(|| "$e0".to_owned()));
                let store = Run::old_one(&scope);
                let mut run = Run::with_file(store, scope, &[(KEPT, false)]);
                assert_eq!(run.composer(), KEPT, "{said}");
                run.pause();
                if told_first {
                    run.answer();
                }
                (way.does)(&mut run);
                run.pause();
                if !told_first {
                    run.answer();
                }
                run.pause();
                assert_eq!(
                    (run.composer(), run.held()),
                    (way.written, way.written),
                    "{said}"
                );
                assert_eq!(run.sent, way.sent, "{said}");
                assert_eq!(run.after_a_restart(), way.written, "{said}");
            }
        }
    }
}

/// The user deleted the draft without a connection, and quit: it is gone, and nothing is in
/// the way of what they write now.
#[test]
fn a_draft_deleted_without_a_connection_is_gone_after_the_drafts_file_was_read() {
    for written in ["", "mine"] {
        let scope = ("!a:x".to_owned(), None);
        let mut run = Run::with_file(Run::old_one(&scope), scope, &[("", false)]);
        run.type_text(written);
        run.work();
        run.answer();
        run.pause();
        assert_eq!((run.composer(), run.held()), (written, written));
    }
}

/// The drafts file goes once the store has said that it holds what was in it, and not
/// before: not while it refuses it, nor as the worker went before it could say so. A quit
/// meanwhile writes the file again, as the drafts are then.
#[test]
fn the_drafts_file_stays_until_the_store_holds_what_was_in_it() {
    let scope = || ("!a:x".to_owned(), None);
    let start = || Run::with_file(Run::old_one(&scope()), scope(), &[(KEPT, false)]);
    let mut run = start();
    assert!(!run.file_goes());
    run.work();
    assert!(run.file_goes());
    assert!(!run.file_goes(), "once");
    assert!(run.quit_file().is_none(), "nothing in plain text any more");

    // Refused, and written on: tried again until it is stored.
    let mut run = start();
    run.store.full = true;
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
    let mut run = start();
    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.crash();
    assert_eq!(run.quit_file().expect("it is kept").text, KEPT);
    let mut run = start();
    run.crash();
    assert!(!run.file_goes());
    run.worker_is_back();
    assert_eq!(run.held(), KEPT);
    assert!(run.file_goes());
    assert_eq!(run.composer(), KEPT);

    // The session has to be confirmed again while the store takes nothing.
    let mut run = start();
    run.store.full = true;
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
    let start = |rooms: &[&str]| {
        let drafts = rooms.iter().map(|room| PendingDraft {
            room_id: (*room).to_owned(),
            thread: None,
            text: format!("for {room}"),
            below_stored: false,
        });
        let loaded = PendingDraftsLoad::Ready(drafts.collect());
        let scope = ("!a:x".to_owned(), None);
        let mut run = Run::not_logged_in(Run::old_one(&scope), scope);
        run.app.drafts_file_was_read(ME, Some(loaded));
        run.log_in();
        run
    };
    let rooms = |file: Option<crate::app::drafts::PendingDraftsFile>| {
        let drafts = file.expect("it changes").drafts.into_iter();
        drafts.map(|draft| draft.room_id).collect::<Vec<_>>()
    };
    let mut run = start(&["!nowhere:x", "!a:x"]);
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
    let mut run = start(&["!a:x"]);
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
    let of_b = || {
        Run::with_file(
            Store::default(),
            ("!b:x".to_owned(), None),
            &[(KEPT, false)],
        )
    };
    let mut run = Run::not_logged_in(Store::default(), ("!b:x".to_owned(), None));
    run.finds_file(&[(KEPT, false)]);
    run.app
        .on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
    run.store.full = true;
    listing(&mut run, &["!a:x"]);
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
        let mut run = of_b();
        run.store.full = true;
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

/// The worker has gone as the app hears of the login, and the app is quit: what the drafts file
/// held is written back above what this run wrote. Its own draft of a conversation that is not open
/// is in the store since a while, and not written in plain text: the text of the file goes below
/// that one.
#[test]
fn a_quit_without_a_worker_writes_back_what_the_drafts_file_held() {
    let logs_in_without_a_worker = |run: &mut Run, file: &str| {
        run.finds_file(&[(file, false)]);
        run.app
            .on_matrix(MatrixEvent::LoggedIn { user_id: ME.into() });
    };
    let mut run = Run::new(false);
    run.crash();
    logs_in_without_a_worker(&mut run, KEPT);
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
        logs_in_without_a_worker(&mut run, "from the file");
        let kept = run
            .quit_file()
            .expect("it says now that it goes below the stored one");
        assert_eq!(kept.text, "from the file");
        assert!(kept.below_stored);
        let file = [(&*kept.text, kept.below_stored)];
        let mut next = Run::with_file(std::mem::take(&mut run.store), run.scope.clone(), &file);
        next.work();
        next.answer();
        assert_eq!(next.composer(), format!("{OLD}!\n\nfrom the file"));
    }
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

/// The folder was too slow as the app started, and the session has to be confirmed again later: the
/// login after that finds the file. What this run has written meanwhile is newer, wherever it is by
/// now, and stays below the text of the file. So it is as the store has got the last of it, and the
/// app did not hear of that.
#[test]
fn what_was_written_before_the_drafts_file_could_be_read_outlives_a_new_login() {
    let both = "from yesterday\n\nwritten today";
    let cases = [(false, false), (false, true), (true, false), (true, true)];
    let cases = cases.map(|case| [(case, false), (case, true)]);
    for ((told, stored), unheard) in cases.into_iter().flatten() {
        let case = format!("told: {told}, stored: {stored}, unheard: {unheard}");
        let mut run = Run::not_logged_in(Store::default(), ("!a:x".to_owned(), None));
        run.app.drafts_file_was_read(ME, None);
        run.log_in();
        if told {
            run.answer();
        }
        run.type_text("written today");
        if stored {
            run.pause();
            assert_eq!(run.held(), "written today", "{case}");
            run.app
                .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
        }
        run.finds_file(&[("from yesterday", false)]);
        if unheard {
            run.session_ends_without_an_answer();
        } else {
            run.must_log_in_again();
            run.store.first.clear();
            run.log_in();
            run.work();
        }
        run.answer();
        run.pause();
        assert_eq!((run.composer(), run.held()), (both, both), "{case}");
        assert_eq!(run.after_a_restart(), both, "{case}");
    }
}

/// A change of the drafts file was due, and the app is quit before it began: what the quit
/// writes is what the file holds from then on. Nor does another account's end change it.
#[test]
fn a_change_of_the_drafts_file_that_was_due_does_not_undo_what_a_quit_wrote() {
    let scope = || ("!a:x".to_owned(), None);
    let start = || Run::with_file(Run::old_one(&scope()), scope(), &[(KEPT, false)]);
    let mut run = start();
    run.work();
    run.crash();
    run.app.after_a_pause();
    run.type_text(" and more");
    let kept = run.quit_file().expect("the store has only a part");
    assert_eq!(kept.text, format!("{KEPT} and more"));
    assert!(run.app.take_pending_drafts_left().is_none());

    for refused in [false, true] {
        let mut run = start();
        run.store.full = refused;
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
    let scope = ("!a:x".to_owned(), None);
    let mut run = Run::with_file(Run::old_one(&scope), scope, &[(KEPT, false)]);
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
        let loaded = PendingDraftsLoad::Ready(vec![draft()]);
        run.app.drafts_file_was_read_at_quit(ME, Some(loaded));
    }
    now(run.app.take_unsaved_drafts_for_quit());
    run.app.shut_down_worker();
    run.work();
    now(run.app.take_pending_drafts_at_close());
    texts.sort();
    assert_eq!(texts, ["from the file".to_owned(), format!("{OLD}!")]);
}

/// The app is closed without a worker, before the drafts file was read, which says that the draft was
/// deleted. This run has stored a newer one a while ago, and has nothing to write: the file does not
/// stay as it was, or the next start would delete that.
#[test]
fn a_drafts_file_that_a_quit_has_read_is_written_anew_or_goes() {
    for below_stored in [false, true] {
        for logged_out in [false, true] {
            let why = format!("below: {below_stored}, logged out: {logged_out}");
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
            let left = run.quit_before_the_file_is_read(&[("", below_stored)]);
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
    run.app
        .drafts_file_was_read(ME, Some(PendingDraftsLoad::Locked));
    assert!(run.app.pending_drafts_to_read_before_quit().is_none());
    assert!(run.app.take_unsaved_drafts_for_quit().is_none());
    assert!(run.app.take_pending_drafts_at_close().is_none());
}

/// The file of one account was to be changed as its session ended for good, and another
/// account finds one there that is left alone (of a newer version, or it cannot be read).
#[test]
fn a_drafts_file_that_is_left_alone_is_not_changed_for_the_account_before() {
    let scope = ("!a:x".to_owned(), None);
    let mut run = Run::with_file(Run::old_one(&scope), scope, &[(KEPT, false)]);
    run.work();
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.app.modal = None;
    let bob = "@bob:x".to_owned();
    run.app
        .drafts_file_was_read(&bob, Some(PendingDraftsLoad::Locked));
    run.app.on_matrix(MatrixEvent::LoggedIn { user_id: bob });
    assert!(run.app.take_pending_drafts_left().is_none());
    run.app.offline_drafts.clear_file_locked();
    assert!(run.app.take_pending_drafts_at_close().is_none());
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

/// The user had deleted what they wrote below a draft that they were never told, and the store
/// refuses that as the next run hands it over. Then it tells its draft, and the worker crashes. What
/// the file waits for is handed over once more, and is by now what was told.
#[test]
fn what_the_drafts_file_waits_for_does_not_go_over_a_draft_that_was_told_since() {
    for (kept, now) in [("", OLD.to_owned()), (KEPT, format!("{OLD}\n\n{KEPT}"))] {
        for elsewhere in [false, true] {
            let scope = ("!a:x".to_owned(), None);
            let mut store = Run::old_one(&scope);
            store.full = true;
            let mut run = Run::with_file(store, scope, &[(kept, true)]);
            run.work();
            if elsewhere {
                run.app.perform(Action::OpenRoom(1));
            }
            run.answer();
            run.crash();
            run.store.full = false;
            run.worker_is_back();
            assert_eq!(run.held(), now, "{elsewhere}");
            run.app.perform(Action::OpenRoom(0));
            run.pause();
            assert_eq!((run.composer(), run.held()), (&*now, &*now), "{elsewhere}");
        }
    }
}

/// The store tells its draft while the user writes on in the one that the file waits for. They take
/// that back at once. So the draft is as it was handed over, and nobody keeps what was deleted, for
/// the next session or for the next start.
#[test]
fn what_is_deleted_before_it_was_stored_is_not_what_the_drafts_file_waits_for() {
    for store_stays in [false, true] {
        let scope = ("!a:x".to_owned(), None);
        let store = Store {
            full: true,
            ..Store::default()
        };
        let mut run = Run::with_file(store, scope.clone(), &[(KEPT, true)]);
        run.work();
        run.type_text("!");
        run.answer();
        assert_eq!(run.composer(), format!("{KEPT}!"));
        run.take_back(1);
        let waits = &run.app.offline_drafts.file_waits[&scope];
        assert_eq!((&*waits.text, waits.below_stored), (KEPT, false));
        match store_stays {
            true => run.must_log_in_again(),
            false => run.app.on_matrix(MatrixEvent::NeedLogin { reason: None }),
        }
        let left = run.quit_file().expect("no store has it");
        assert_eq!(left.text, KEPT, "{store_stays}");
    }
}
