use std::time::Duration;

use super::super::PendingDraftsLoad;
use super::super::late::{ME, OLD, Run, Store};
use crate::action::{Action, Pane};
use crate::input::KeyCode;
use crate::matrix::MatrixEvent;

const BOB: &str = "@bob:x";

fn login(user: &str) -> MatrixEvent {
    MatrixEvent::LoggedIn {
        user_id: user.to_owned(),
    }
}

/// A start with [`OLD`] in the store, and `text` in the drafts file.
fn start(text: &str, below_stored: bool) -> Run {
    let scope = ("!a:x".to_owned(), None);
    Run::with_file(Run::old_one(&scope), scope, &[(text, below_stored)])
}

/// Each login waits for the file of its own account, and for no other's; not again once that was
/// read, and put where it belongs.
#[test]
fn a_login_waits_until_the_drafts_file_of_its_account_is_read() {
    let mut run = Run::not_logged_in(Store::default(), ("!a:x".to_owned(), None));
    assert_eq!(run.app.drafts_file_before(&login(ME)), Some(ME));
    assert_eq!(run.app.drafts_file_before(&MatrixEvent::NewLogin), None);

    // There is none.
    run.app
        .drafts_file_was_read(ME, Some(PendingDraftsLoad::Missing));
    assert_eq!(run.app.drafts_file_before(&login(ME)), None);
    assert_eq!(run.app.drafts_file_before(&login(BOB)), Some(BOB));
    run.log_in();
    assert!(run.app.offline_drafts.file_is_settled());
    // By the next one somebody may have put one there.
    assert_eq!(run.app.drafts_file_before(&login(ME)), Some(ME));

    let run = start("of the file", false);
    assert_eq!(run.app.drafts_file_before(&login(ME)), None);
    assert_eq!(run.app.drafts_file_before(&login(BOB)), Some(BOB));
}

/// What the file has is there as the session begins, before the store has told anything: each
/// draft goes to the store once, in the place of the older one or below it.
#[test]
fn the_login_puts_the_drafts_of_the_file_where_they_belong() {
    for (below_stored, all) in [(false, "new".to_owned()), (true, format!("{OLD}\n\nnew"))] {
        let mut run = start("new", below_stored);
        assert_eq!(run.composer(), "new");
        run.work();
        assert_eq!(run.held(), all);
        assert!(run.file_goes());
        run.answer();
        assert_eq!(run.composer(), all);
        assert_eq!(run.after_a_restart(), all);
    }
}

/// A file that is left alone (of a later version, or the folder does not answer) holds nobody up:
/// what is written goes to the store. But it is still there for the next start, which has to know
/// where drafts came back; and no quit writes over it, unless it can read it.
#[test]
fn a_drafts_file_that_cannot_be_read_holds_nothing_up() {
    for loaded in [None, Some(PendingDraftsLoad::Locked)] {
        let is_late = loaded.is_none();
        let store = Store::default();
        let mut run = Run::not_logged_in(store, ("!a:x".to_owned(), None));
        run.app.drafts_file_was_read(ME, loaded);
        assert_eq!(run.app.drafts_file_before(&login(ME)), None);
        run.log_in();
        run.type_text("mine");
        run.pause();
        assert_eq!(run.held(), "mine");
        assert!(!run.app.offline_drafts.file_is_settled());
        run.crash();
        run.type_text(", and more");
        let owner = run.app.pending_drafts_to_read_before_quit();
        assert_eq!(owner.is_some(), is_late);
        if let Some(owner) = owner {
            run.app.drafts_file_was_read_at_quit(&owner, None);
        }
        assert!(run.quit_file().is_none());
    }
}

/// The folder was too slow as the app started, and it answers as the app closes. The user has
/// written something in the same conversation since, which the store has, or nobody as the worker
/// went. At the next start the file's text is above that: by itself it would take its place.
#[test]
fn a_drafts_file_that_was_late_is_read_as_the_app_closes() {
    for crashed in [false, true] {
        let scope = ("!a:x".to_owned(), None);
        let mut run = Run::not_logged_in(Store::default(), scope.clone());
        run.app.drafts_file_was_read(ME, None);
        run.log_in();
        run.answer();
        run.type_text("mine");
        run.pause();
        assert_eq!(run.held(), "mine");
        if crashed {
            run.crash();
            run.type_text(", and more");
        }
        let all = format!("of the file\n\n{}", run.composer());
        let left = run.quit_before_the_file_is_read(&[("of the file", false)]);
        run.work();
        let left: Vec<(&str, bool)> = left.iter().map(|it| (&*it.0, it.1)).collect();
        let mut next = Run::with_file(std::mem::take(&mut run.store), scope, &left);
        next.answer();
        next.pause();
        assert_eq!((next.composer(), next.held()), (&*all, &*all), "{crashed}");
    }
}

/// The user writes without a worker, and the login after that finds a file (another program of the
/// same account has left it): the store gets both as one text. Were the newer one there alone for a
/// moment, and this run killed in it, the next start would put the file's in its place.
#[test]
fn what_was_written_without_a_worker_goes_to_the_store_with_the_text_of_the_file() {
    let mut run = Run::new(false);
    run.app.no_pending_drafts_file(ME);
    run.answer();
    run.crash();
    run.type_text(", and mine");
    run.app.perform(Action::OpenRoom(1));
    run.app.perform(Action::Focus(Pane::Composer));
    run.type_text("elsewhere");
    run.finds_file(&[("of the file", false)]);
    let (handle, commands) = crate::matrix::MatrixHandle::for_test();
    run.app.attach_worker(handle);
    run.commands = commands;
    run.app.on_matrix(login(ME));
    let stored = std::iter::from_fn(|| run.commands.try_recv().ok());
    let stored = stored.filter_map(|command| match command {
        crate::matrix::MatrixCmd::SaveDraft { room_id, text, .. } => Some((room_id, text)),
        _ => None,
    });
    let mut stored: Vec<(String, String)> = stored.collect();
    stored.sort();
    let both = format!("of the file\n\n{OLD}, and mine");
    assert_eq!(
        stored,
        [
            ("!a:x".to_owned(), both),
            ("!b:x".to_owned(), "elsewhere".to_owned())
        ]
    );
}

/// The folder was too slow as the app started. Meanwhile the user has seen the store's draft, which
/// is in the file too, and has sent it, taken it back or changed it. It does not come back as the
/// file is read at last: at the next login of the same run, or as the app closes, with a worker or
/// without one. Nor does the next start find it in the file.
#[test]
fn what_was_told_without_the_drafts_file_does_not_come_back_with_it() {
    for (way, below_stored) in (0..3).flat_map(|way| [(way, false), (way, true)]) {
        for now in ["", "another"] {
            let case = format!("{way} {below_stored} {now:?}");
            let scope = ("!a:x".to_owned(), None);
            let mut run = Run::not_logged_in(Run::old_one(&scope), scope.clone());
            run.app.drafts_file_was_read(ME, None);
            run.log_in();
            run.answer();
            assert_eq!(run.composer(), OLD);
            run.field(now);
            run.pause();
            assert_eq!(run.held(), now);
            let file = [(OLD, below_stored)];
            let left = match way {
                0 => {
                    run.must_log_in_again();
                    run.finds_file(&file);
                    run.log_in();
                    run.answer();
                    run.pause();
                    assert_eq!((run.composer(), run.held()), (now, now), "{case}");
                    assert!(run.file_goes(), "{case}");
                    Vec::new()
                }
                1 => run.quit_before_the_file_is_read(&file),
                _ => {
                    run.crash();
                    run.quit_before_the_file_is_read(&file)
                }
            };
            run.work();
            let left: Vec<(&str, bool)> = left.iter().map(|it| (&*it.0, it.1)).collect();
            run.store.first.clear();
            let mut next = Run::with_file(std::mem::take(&mut run.store), scope, &left);
            next.answer();
            next.pause();
            assert_eq!((next.composer(), next.held()), (now, now), "{case}");
        }
    }
}

/// So it is not if the file has something that nobody was told: that and what the user has written
/// both stay, the file's above.
#[test]
fn what_only_a_late_drafts_file_has_goes_above_what_was_written() {
    for at_quit in [false, true] {
        let scope = ("!a:x".to_owned(), None);
        let mut run = Run::not_logged_in(Run::old_one(&scope), scope.clone());
        run.app.drafts_file_was_read(ME, None);
        run.log_in();
        run.answer();
        run.field("another");
        run.pause();
        let file = [("of the file", false)];
        let mut left = Vec::new();
        if at_quit {
            left = run.quit_before_the_file_is_read(&file);
        } else {
            run.must_log_in_again();
            run.finds_file(&file);
            run.log_in();
        }
        run.answer();
        let left: Vec<(&str, bool)> = left.iter().map(|it| (&*it.0, it.1)).collect();
        run.store.first.clear();
        let mut next = Run::with_file(std::mem::take(&mut run.store), scope, &left);
        next.answer();
        assert_eq!(next.composer(), "of the file\n\nanother", "{at_quit}");
    }
}

/// The worker went before it had told the store's draft, which by then was what the user had written
/// in this run alone. They delete that. The same words are in the late file, by another run: nobody
/// was told those.
#[test]
fn what_this_run_wrote_is_not_what_the_store_told_without_the_drafts_file() {
    for at_quit in [false, true] {
        let scope = ("!a:x".to_owned(), None);
        let mut run = Run::not_logged_in(Store::default(), scope.clone());
        run.app.drafts_file_was_read(ME, None);
        run.log_in();
        run.field("Thanks");
        run.pause();
        run.crash();
        run.app.drafts_file_was_read(ME, None);
        run.worker_is_back();
        // (Read before the app handed it over once more.)
        run.app.on_matrix(MatrixEvent::Draft {
            room_id: scope.0.clone(),
            thread: None,
            text: "Thanks".to_owned(),
        });
        assert_eq!((run.composer(), run.held()), ("Thanks", "Thanks"));
        run.field("");
        run.pause();
        assert_eq!(run.held(), "");
        let file = [("Thanks", false)];
        let mut left = Vec::new();
        if at_quit {
            left = run.quit_before_the_file_is_read(&file);
        } else {
            run.must_log_in_again();
            run.finds_file(&file);
            run.log_in();
        }
        run.work();
        let left: Vec<(&str, bool)> = left.iter().map(|it| (&*it.0, it.1)).collect();
        run.store.first.clear();
        let mut next = Run::with_file(std::mem::take(&mut run.store), scope, &left);
        next.answer();
        assert_eq!(next.composer(), "Thanks", "{at_quit}");
    }
}

/// The app is quit right after a message was sent whose text was told as the stored draft. Until the
/// send queue has it nothing is given to the store, and then it is: so the folder is asked again.
#[test]
fn a_quit_asks_a_slow_folder_again_also_for_a_message_on_its_way() {
    let scope = ("!a:x".to_owned(), None);
    let mut run = Run::not_logged_in(Run::old_one(&scope), scope.clone());
    run.app.drafts_file_was_read(ME, None);
    run.log_in();
    run.answer();
    run.pause();
    run.key(KeyCode::Enter);
    assert!(run.app.texts_out());
    let left = run.quit_before_the_file_is_read(&[(OLD, false)]);
    run.work();
    assert_eq!(run.held(), "");
    assert!(left.is_empty());
}

/// What the store refuses as the app closes is in no file if that is left alone: the log says so, by
/// the number of drafts.
#[test]
fn a_draft_that_is_refused_last_and_cannot_be_in_the_file_is_logged() {
    for loaded in [None, Some(PendingDraftsLoad::Locked)] {
        let scope = ("!a:x".to_owned(), None);
        let mut run = Run::not_logged_in(Store::default(), scope);
        run.app.drafts_file_was_read(ME, loaded);
        run.log_in();
        run.answer();
        run.store.full = true;
        run.type_text("mine");
        run.pause();
        let log = crate::logging::logged("matrix_rat=warn", || {
            assert!(run.app.take_pending_drafts_at_close().is_none());
        });
        assert!(log.contains("count=1") && !log.contains("mine"), "{log}");
        run.store.full = false;
        run.app.retry_unsaved_drafts(Duration::ZERO);
        run.work();
        let log = crate::logging::logged("matrix_rat=warn", || {
            assert!(run.app.take_pending_drafts_at_close().is_none());
        });
        assert_eq!(log, "");
    }
}

/// A folder that did not answer is asked once more at the quit only for a run that has given the
/// store something, or has something that nobody else has. Who has only looked does not wait.
#[test]
fn a_quit_asks_a_slow_folder_again_only_if_it_must() {
    let start = || {
        let scope = ("!a:x".to_owned(), None);
        let mut run = Run::not_logged_in(Run::old_one(&scope), scope);
        run.app.drafts_file_was_read(ME, None);
        run.log_in();
        run.answer();
        run.pause();
        assert_eq!(run.composer(), OLD);
        run
    };
    let mut run = start();
    assert_eq!(run.app.pending_drafts_to_read_before_quit(), None);
    let mut run = start();
    run.type_text(", and mine");
    run.pause();
    let owner = run.app.pending_drafts_to_read_before_quit();
    assert_eq!(owner.as_deref(), Some(ME));
    // It does not answer then either, or what it has is of a later version: the file stays.
    for loaded in [None, Some(PendingDraftsLoad::Locked)] {
        run.app.drafts_file_was_read_at_quit(ME, loaded);
        assert!(run.quit_file().is_none());
        assert!(run.app.take_pending_drafts_at_close().is_none());
    }
    let mut run = start();
    run.crash();
    run.type_text(", and mine");
    let owner = run.app.pending_drafts_to_read_before_quit();
    assert_eq!(owner.as_deref(), Some(ME));
}

/// The file of one account was read, and that of the next one to log in is late. Each has a file of
/// its own: what the store did not take for the first is written as the app closes.
#[test]
fn a_late_drafts_file_of_one_account_holds_back_nothing_of_another() {
    let mut run = start("of the file", false);
    run.store.full = true;
    run.work();
    run.type_text(", and more");
    run.pause();
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.app.modal = None;
    run.app.drafts_file_was_read(BOB, None);
    run.app.on_matrix(login(BOB));
    let written = run.quit_file().expect("the first account's");
    assert_eq!(written.text, "of the file, and more");
}

/// The user has logged out while the file was being read for a login that the worker told before
/// it heard so: nothing of the file comes back, which goes with the logout.
#[test]
fn a_drafts_file_that_is_read_after_a_logout_brings_nothing_back() {
    let mut run = Run::not_logged_in(Store::default(), ("!a:x".to_owned(), None));
    run.app.explicit_logout = true;
    run.finds_file(&[("of the file", false)]);
    assert!(run.app.offline_drafts.unmerged_file.is_none());
    assert_eq!(run.app.drafts_file_before(&login(ME)), None);
    run.log_in();
    run.answer();
    assert_eq!(run.composer(), "");
}
