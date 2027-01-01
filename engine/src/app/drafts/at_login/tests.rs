use super::super::PendingDraftsLoad;
use super::super::late::{ME, OLD, Run, Store};
use crate::action::{Action, Pane};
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
