use super::super::late::{ME, OLD, Run, Store};
use super::super::{PendingDraft, PendingDraftsLoad, Scope};
use crate::action::{Action, Pane};
use crate::matrix::MatrixEvent;

const BOB: &str = "@bob:x";

fn login(user: &str) -> MatrixEvent {
    MatrixEvent::LoggedIn {
        user_id: user.to_owned(),
    }
}

fn of_the_file(scope: &Scope, text: &str, below_stored: bool) -> PendingDraft {
    PendingDraft {
        room_id: scope.0.clone(),
        thread: scope.1.clone(),
        text: text.to_owned(),
        below_stored,
    }
}

/// A start with `stored` in the store, and `file` in the drafts file: the login of the account.
fn start(stored: &str, file: &[(&str, bool)]) -> Run {
    let scope = ("!a:x".to_owned(), None);
    let mut store = Store::default();
    store.held.insert(scope.clone(), stored.to_owned());
    let drafts = file.iter();
    let drafts = drafts.map(|(text, below)| of_the_file(&scope, text, *below));
    let loaded = PendingDraftsLoad::Ready(drafts.collect());
    let mut run = Run::not_logged_in(store, scope);
    run.app.drafts_file_was_read(ME, Some(loaded));
    run.log_in();
    run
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

    let run = start(OLD, &[("of the file", false)]);
    assert_eq!(run.app.drafts_file_before(&login(ME)), None);
    assert_eq!(run.app.drafts_file_before(&login(BOB)), Some(BOB));
}

/// What the file has is there as the session begins, before the store has told anything: each
/// draft goes to the store once, in the place of the older one or below it.
#[test]
fn the_login_puts_the_drafts_of_the_file_where_they_belong() {
    for (below_stored, all) in [(false, "new".to_owned()), (true, format!("{OLD}\n\nnew"))] {
        let mut run = start(OLD, &[("new", below_stored)]);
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
/// where drafts came back; and no quit writes over it.
#[test]
fn a_drafts_file_that_cannot_be_read_holds_nothing_up() {
    for loaded in [None, Some(PendingDraftsLoad::Locked)] {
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
        assert!(run.app.pending_drafts_to_read_before_quit().is_none());
        assert!(run.quit_file().is_none());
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
    let draft = of_the_file(&run.scope, "of the file", false);
    run.app
        .drafts_file_was_read(ME, Some(PendingDraftsLoad::Ready(vec![draft])));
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
