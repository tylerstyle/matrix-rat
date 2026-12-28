//! The server ends the session: what the app says of its drafts then, what it lets go of, and
//! what the user finds after the next login ([`super::super::last`]).

use super::*;
use crate::matrix::LastDraft;

impl Run {
    /// What the worker is asked to write into the store of the session that has just ended.
    fn last_drafts(&mut self) -> Vec<LastDraft> {
        let mut last = Vec::new();
        while let Ok(command) = self.commands.try_recv() {
            if let MatrixCmd::KeepDrafts { user_id, drafts } = command {
                assert_eq!(user_id, ME);
                last.extend(drafts);
            }
        }
        last
    }

    /// The worker writes the last of the drafts into the store of the session that has just
    /// ended, and says so.
    fn keeps_the_last(&mut self) -> Vec<LastDraft> {
        let last = self.last_drafts();
        for draft in last.clone() {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            let there = self.store.held(&scope).to_owned();
            let first = self.store.first.get(&scope).cloned().unwrap_or(there);
            self.store.held.insert(scope, draft.stored(&first));
        }
        self.store.first.clear();
        self.store.held.retain(|_, draft| !draft.is_empty());
        let places = last
            .iter()
            .map(|it| (it.room_id.clone(), it.thread.clone()));
        self.app.on_matrix(MatrixEvent::DraftsKept {
            user_id: ME.to_owned(),
            places: places.collect(),
        });
        last
    }

    /// The same account logs in again, on a new device: its store gets all drafts of the old one
    /// (`matrix::waited`).
    fn new_device_gets_the_old_drafts(&mut self) {
        self.app.modal = None;
        let places = self.store.held.keys().cloned().collect();
        self.store.first.clear();
        self.app
            .on_matrix(MatrixEvent::DraftsCameBack(Some(places)));
        self.log_in();
    }

    /// The session ends for good, and the same account logs in again. `kept`: the store has the
    /// last of the drafts. Else that took nothing any more.
    fn new_device_with_the_drafts(&mut self, kept: bool) {
        self.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        if kept {
            self.keeps_the_last();
        }
        self.last_drafts();
        self.new_device_gets_the_old_drafts();
    }
}

/// As the server ends a session, for good or until a login again, the app says once what became
/// of the drafts it knows: the store may not have that yet. Of those nobody has touched it says
/// what it was told, or nothing.
#[test]
fn the_last_of_the_drafts_is_said_as_the_session_ends() {
    let is = |last: &LastDraft, text: &str, below_stored| {
        assert_eq!((&*last.text, last.below_stored), (text, below_stored));
    };
    for for_good in [true, false] {
        let ends = |run: &mut Run| {
            run.last_drafts();
            match for_good {
                true => run.app.on_matrix(MatrixEvent::NeedLogin { reason: None }),
                false => run.must_log_in_again(),
            }
            run.last_drafts()
        };
        for thread in [false, true] {
            // Written on after the store has heard of it.
            let mut run = Run::new(thread);
            run.answer();
            run.pause();
            run.type_text(", longer");
            let last = ends(&mut run);
            assert_eq!(last.len(), 1);
            is(&last[0], &format!("{OLD}, longer"), false);
            assert_eq!(
                (&last[0].room_id, &last[0].thread),
                (&run.scope.0, &run.scope.1)
            );

            // Below what the store has, which was not told yet.
            let mut run = Run::new(thread);
            run.type_text("new");
            let last = ends(&mut run);
            assert_eq!(last.len(), 1);
            is(&last[0], "new", true);

            // Deleted.
            let mut run = Run::new(thread);
            run.answer();
            run.pause();
            run.key(KeyCode::Left);
            run.clear();
            let last = ends(&mut run);
            assert_eq!(last.len(), 1);
            is(&last[0], "", false);

            // Sent, and nothing was written after it.
            let mut run = Run::new(thread);
            run.answer();
            run.pause();
            run.key(KeyCode::Enter);
            run.work();
            assert_eq!(run.sent, [OLD]);
            assert!(ends(&mut run).iter().all(|last| last.text.is_empty()));
            assert_eq!(run.held(), "");
        }
        // Nobody has written anything, nor was told anything.
        assert_eq!(ends(&mut Run::new(false)), []);
    }
    // The session has not ended: its stores cannot be read just now.
    let mut run = Run::new(false);
    run.type_text("new");
    run.app.on_matrix(MatrixEvent::Blocked {
        hold: crate::matrix::Hold::Unreadable,
        reason: String::new(),
    });
    assert_eq!(run.last_drafts(), []);
}

/// The store of the session that has ended has the last of a draft, and the app has let go of its
/// own copy. Whatever the user makes of it before the worker has told what is stored, or after
/// that, it is there once, in the composer, in the store and at the next start; on a new device as
/// with the same one.
#[test]
fn a_draft_that_the_store_has_kept_is_there_once() {
    let whole = format!("{OLD}, longer");
    for (thread, stored, for_good) in [
        (false, false, true),
        (false, true, true),
        (true, false, true),
        (true, true, true),
        (false, false, false),
        (true, true, false),
    ] {
        let logs_in_again = |run: &mut Run| {
            if for_good {
                return run.new_device_with_the_drafts(true);
            }
            run.must_log_in_again();
            run.keeps_the_last();
            assert!(run.quit_file().is_none(), "the store has it");
            run.app.modal = None;
            run.log_in();
        };
        for (at_once, more) in [(false, ""), (true, "!"), (false, "!")] {
            let case = format!("{thread} {stored} {for_good} {at_once} {more:?}");
            let mut run = Run::new(thread);
            run.answer();
            run.type_text(", longer");
            if stored {
                run.pause();
            }
            logs_in_again(&mut run);
            assert_eq!(run.held(), whole, "{case}");
            if at_once {
                run.type_text(more);
                run.pause();
            }
            run.answer();
            if !at_once {
                run.pause();
                run.type_text(more);
            }
            run.pause();
            let now = match at_once {
                // The user wrote it before they saw the other.
                true => format!("{whole}\n\n{more}"),
                false => format!("{whole}{more}"),
            };
            assert_eq!((run.composer(), run.held()), (&*now, &*now), "{case}");
            assert_eq!(run.after_a_restart(), now, "{case}");
        }

        // Sent, or taken away.
        for sent in [false, true] {
            let mut run = Run::new(thread);
            run.answer();
            run.type_text(", longer");
            if stored {
                run.pause();
            }
            logs_in_again(&mut run);
            run.answer();
            run.pause();
            match sent {
                true => run.key(KeyCode::Enter),
                false => run.clear(),
            }
            run.pause();
            let case = format!("{thread} {stored} {for_good} {sent}");
            assert_eq!(run.sent.len(), usize::from(sent), "{case}");
            assert_eq!((run.composer(), run.held()), ("", ""), "{case}");
            assert_eq!(run.after_a_restart(), "", "{case}");
        }
    }
}

/// The app lets go of what the store has for certain, and of nothing else: not of the other
/// drafts, nor because of the store of another account, or of a later answer.
#[test]
fn the_app_lets_go_only_of_drafts_that_the_store_has_kept() {
    for for_good in [true, false] {
        let mut run = Run::new(false);
        run.answer();
        run.type_text(", longer");
        run.pause();
        run.app.perform(Action::OpenRoom(1));
        run.type_text("another");
        run.app.note_draft();
        match for_good {
            true => run.app.on_matrix(MatrixEvent::NeedLogin { reason: None }),
            false => run.must_log_in_again(),
        }
        let last = run.last_drafts();
        assert_eq!(last.len(), 2);
        let here = |run: &Run| {
            let mut here: Vec<String> = run
                .app
                .drafts_here(Some(ME))
                .into_iter()
                .filter(|(_, is_one)| *is_one)
                .map(|((room, _), _)| room)
                .collect();
            here.sort();
            here
        };
        let kept = |run: &mut Run, user_id: &str, rooms: &[&str]| {
            let places = rooms.iter().map(|room| ((*room).to_owned(), None));
            run.app.on_matrix(MatrixEvent::DraftsKept {
                user_id: user_id.to_owned(),
                places: places.collect(),
            });
        };
        kept(&mut run, "@bob:x", &["!a:x", "!b:x"]);
        kept(&mut run, ME, &["!elsewhere:x"]);
        assert_eq!(here(&run), ["!a:x", "!b:x"]);
        kept(&mut run, ME, &["!a:x"]);
        assert_eq!(here(&run), ["!b:x"]);
        let file = run.app.take_unsaved_drafts_for_quit().unwrap().drafts;
        let file: Vec<&str> = file.iter().map(|draft| draft.text.as_str()).collect();
        assert_eq!(file, ["another"], "the store does not have it");
    }
}

/// So it is where the new store takes nothing at first: what the user writes meanwhile stays
/// below it.
#[test]
fn a_draft_that_the_store_has_kept_is_there_once_though_the_new_one_is_full() {
    for thread in [false, true] {
        let mut run = Run::new(thread);
        run.answer();
        run.type_text(", longer");
        run.store.full = true;
        run.new_device_with_the_drafts(true);
        run.work();
        run.app.after_a_pause();
        run.type_text("more");
        run.answer();
        let now = format!("{OLD}, longer\n\nmore");
        assert_eq!(run.composer(), now, "{thread}");
        run.store.full = false;
        run.pause();
        run.app.retry_unsaved_drafts(Duration::ZERO);
        run.work();
        assert_eq!(run.held(), now, "{thread}");
        assert_eq!(run.after_a_restart(), now, "{thread}");
    }
}

/// The disk was full as the session ended, or the app was killed: the old store has the draft
/// as it was before, and the app its own. Then both are there, for nothing says which of them
/// the user wants.
#[test]
fn an_earlier_form_that_the_old_store_has_is_not_dropped() {
    let mut run = Run::new(false);
    run.answer();
    run.type_text(", longer");
    run.new_device_with_the_drafts(false);
    run.work();
    run.answer();
    run.pause();
    let both = format!("{OLD}\n\n{OLD}, longer");
    assert_eq!((run.composer(), run.held()), (&*both, &*both));
}

/// The app was closed at the login screen. The drafts file has only what the store does not: if
/// the worker had not answered yet that is all of it, and the same text is still there once.
#[test]
fn a_draft_is_there_once_after_a_quit_at_the_login_screen() {
    let whole = format!("{OLD}, longer");
    for (answered, more, read_first) in [
        (true, "", false),
        (true, "!", false),
        (false, "", false),
        (false, "", true),
        (false, "!", false),
    ] {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.type_text(", longer");
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let file = match answered {
            true => {
                run.keeps_the_last();
                run.quit_file()
            }
            false => {
                let kept = run.quit_file();
                run.keeps_the_last();
                kept
            }
        };
        assert_eq!(file.is_some(), !answered);
        let places = vec![run.scope.clone()];
        let mut next = Run::on(std::mem::take(&mut run.store), run.scope.clone());
        next.app
            .on_matrix(MatrixEvent::DraftsCameBack(Some(places)));
        if read_first && let Some(kept) = &file {
            next.read_file(&kept.text, kept.below_stored);
        }
        next.answer();
        if !read_first && let Some(kept) = &file {
            next.read_file(&kept.text, kept.below_stored);
        }
        next.pause();
        next.type_text(more);
        next.pause();
        let now = format!("{whole}{more}");
        let case = format!("{answered} {more:?} {read_first}");
        assert_eq!((next.composer(), next.held()), (&*now, &*now), "{case}");
        assert_eq!(next.after_a_restart(), now, "{case}");
    }
}
