//! The server ends the session: what the app says of its drafts then, what it lets go of, and
//! what the user finds after the next login ([`super::super::last`]).

use std::time::Duration;

use super::{KEPT, ME, OLD, Run, Store};
use crate::action::Action;
use crate::app::drafts::{App, PendingDraft, Scope};
use crate::input::KeyCode;
use crate::matrix::{LastDraft, MatrixCmd, MatrixEvent, MatrixHandle};

impl Run {
    /// What the worker is asked to write into the store of the session that has just ended.
    pub(super) fn last_drafts(&mut self) -> Vec<LastDraft> {
        let mut last = Vec::new();
        while let Ok(command) = self.commands.try_recv() {
            if let MatrixCmd::KeepDrafts {
                user_id, drafts, ..
            } = command
            {
                assert_eq!(user_id, ME);
                last.extend(drafts);
            }
        }
        last
    }

    /// The worker writes the last of the drafts into the store of the session that has just
    /// ended, and says so.
    pub(super) fn keeps_the_last(&mut self) -> Vec<LastDraft> {
        let last = self.stores_the_last();
        let places = last
            .iter()
            .map(|it| (it.room_id.clone(), it.thread.clone()));
        self.app.on_matrix(MatrixEvent::DraftsKept {
            user_id: ME.to_owned(),
            places: places.collect(),
            noted: false,
        });
        last
    }

    fn stores_the_last(&mut self) -> Vec<LastDraft> {
        let last = self.last_drafts();
        for draft in last.clone() {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            let there = self.store.held(&scope).to_owned();
            let first = self.store.first.get(&scope).cloned().unwrap_or(there);
            self.store.held.insert(scope, draft.stored(&first));
        }
        self.store.first.clear();
        self.store.held.retain(|_, draft| !draft.is_empty());
        last
    }

    /// The server ends the session, which goes on after the password. Its store gets the last of
    /// the drafts, and the app does not hear of that.
    pub(super) fn session_ends_without_an_answer(&mut self) {
        let (handle, commands) = MatrixHandle::for_test();
        self.app.attach_worker(handle);
        self.commands = commands;
        self.must_log_in_again();
        self.stores_the_last();
        self.log_in();
        self.work();
    }

    /// The same account logs in again, on a new device: its store gets all drafts of the old one
    /// (`matrix::waited`).
    fn new_device_gets_the_old_drafts(&mut self) {
        self.app.modal = None;
        let places = self.store.held.keys().cloned().collect();
        self.store.first.clear();
        self.app.on_matrix(MatrixEvent::DraftsCameBack {
            places: Some(places),
            note: None,
        });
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

/// An earlier run has replaced or deleted a stored draft, which only the drafts file knows. Before
/// the store has told that draft, and while there is no worker, the user types something there and
/// deletes it. Then the session ends, and goes on after the password: its store was given nothing
/// there, and the draft is what the earlier run made of it.
#[test]
fn what_was_typed_and_deleted_before_a_session_ended_brings_no_older_draft_back() {
    for left in [KEPT, ""] {
        let mut run = Run::new(false);
        run.pause();
        run.crash();
        run.type_text("x");
        run.pause();
        run.take_back(1);
        run.pause();
        let (handle, commands) = MatrixHandle::for_test();
        run.app.attach_worker(handle);
        run.commands = commands;
        run.must_log_in_again();
        let last = run.keeps_the_last();
        let last = last.iter().map(|it| (&*it.text, it.below_stored));
        assert_eq!(last.collect::<Vec<_>>(), [("", true)]);
        run.log_in();
        run.work();
        assert_eq!(run.held(), OLD);
        run.read_file(left, false);
        run.work();
        assert_eq!(run.held(), left);
        run.answer();
        run.pause();
        assert_eq!((run.composer(), run.held()), (left, left));
    }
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
                noted: false,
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
        next.app.on_matrix(MatrixEvent::DraftsCameBack {
            places: Some(places),
            note: None,
        });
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

impl Run {
    /// The app is closed while the drafts file, which has `text` for the conversation, was not
    /// read yet. Gives what is written into it first.
    fn quits_with_a_file_of_its_own(&mut self, text: &str, below_stored: bool) -> PendingDraft {
        let owner = self.app.pending_drafts_to_read_before_quit();
        let draft = PendingDraft {
            room_id: self.scope.0.clone(),
            thread: self.scope.1.clone(),
            text: text.to_owned(),
            below_stored,
        };
        let owner = owner.expect("it was not read");
        self.app.keep_unmerged_pending_drafts(&owner, vec![draft]);
        self.quit_file().expect("it is written anew")
    }
}

/// So it is where the drafts file has a text of its own, which nobody has seen yet. The app joins
/// the two as it is closed; once the worker has answered only the file's own is left there. After
/// a login on the same device, too.
#[test]
fn a_text_that_only_the_file_had_is_there_once_as_well() {
    let ways = [
        ("", true, "the old draft\n\nof the file"),
        (", longer", true, "of the file\n\nthe old draft, longer"),
        (", longer", false, "of the file\n\nthe old draft, longer"),
        // (It is newer than one that nobody has touched.)
        ("", false, "of the file"),
    ];
    let ways = ways.into_iter().flat_map(|way| [(way, true), (way, false)]);
    for ((more, below_stored, joined), for_good) in ways {
        let case = format!("{more:?} {below_stored} {for_good}");
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.type_text(more);
        match for_good {
            true => run.app.on_matrix(MatrixEvent::NeedLogin { reason: None }),
            false => run.must_log_in_again(),
        }
        let written = run.quits_with_a_file_of_its_own("of the file", below_stored);
        // (The same store has the stored one still: nothing of it need be in the file.)
        let joined = match for_good || !more.is_empty() {
            true => joined,
            false => "of the file",
        };
        assert_eq!(written.text, joined, "{case}");
        run.keeps_the_last();
        let left = match run.app.take_pending_drafts_at_close() {
            Some(file) => file.drafts,
            None => vec![written],
        };
        let left: Vec<_> = left.iter().map(|it| (&*it.text, it.below_stored)).collect();
        // (The same store has nothing new then: there the file's takes its place.)
        let is_newer = !for_good && more.is_empty() && !below_stored;
        assert_eq!(left, [("of the file", !is_newer)], "{case}");

        let mut next = Run::on(std::mem::take(&mut run.store), run.scope.clone());
        let places = for_good.then(|| run.scope.clone());
        next.app.on_matrix(MatrixEvent::DraftsCameBack {
            places: Some(places.into_iter().collect()),
            note: None,
        });
        next.answer();
        next.read_file("of the file", !is_newer);
        next.pause();
        let now = match is_newer {
            true => "of the file".to_owned(),
            false => format!("{OLD}{more}\n\nof the file"),
        };
        assert_eq!((next.composer(), next.held()), (&*now, &*now), "{case}");
        assert_eq!(next.after_a_restart(), now, "{case}");
    }
}

/// The store tells its draft above what the file waits for, and the session ends before that is
/// stored as one. The store it had keeps all of it. So the file waits for nothing any more: the next
/// store would be given a part of the draft once more.
#[test]
fn what_the_store_has_kept_below_another_text_leaves_the_file() {
    let mut run = Run::new(false);
    run.type_text("mine");
    run.read_file(OLD, true);
    assert_eq!(run.composer(), format!("{OLD}\n\nmine"));
    run.app.on_matrix(MatrixEvent::Draft {
        room_id: run.scope.0.clone(),
        thread: None,
        text: "told".to_owned(),
    });
    let whole = format!("told\n\n{OLD}\n\nmine");
    assert_eq!(run.composer(), whole);
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    let kept = run.keeps_the_last();
    assert_eq!(kept.iter().map(|it| &it.text).collect::<Vec<_>>(), [&whole]);
    assert!(run.quit_file().is_none());
}

/// A draft came back, and the user has not touched it. Closed at the login screen before it has read
/// the drafts file, the app leaves there only what that had itself. Until the user was told what
/// came back the next start says it once more, and then all of the file goes below it.
#[test]
fn what_came_back_is_there_once_beside_a_text_that_only_the_file_had() {
    for again in [true, false] {
        let came = |app: &mut App, scope: &Scope| {
            app.on_matrix(MatrixEvent::DraftsCameBack {
                places: Some(vec![scope.clone()]),
                note: Some(1),
            });
        };
        let mut run = Run::on(Store::default(), ("!a:x".to_owned(), None));
        run.answer();
        run.store.held.insert(run.scope.clone(), OLD.to_owned());
        run.crash();
        came(&mut run.app, &run.scope);
        run.worker_is_back();
        run.answer();
        run.pause();
        assert_eq!(run.composer(), OLD);
        run.must_log_in_again();
        let written = run.quits_with_a_file_of_its_own("of the file", false);
        assert_eq!(
            (&*written.text, written.below_stored),
            ("of the file", true)
        );

        let mut next = Run::on(std::mem::take(&mut run.store), run.scope.clone());
        if again {
            came(&mut next.app, &run.scope);
        }
        next.answer();
        next.read_file(&written.text, written.below_stored);
        next.pause();
        let now = format!("{OLD}\n\nof the file");
        assert_eq!((next.composer(), next.held()), (&*now, &*now), "{again}");
    }
}

/// Until the user was told what came back, every start of the worker says it once more. What they
/// have done there since is newer than that. But something more may have come back meanwhile, and
/// that nobody has seen.
#[test]
fn a_draft_that_was_deleted_after_it_came_back_is_not_told_anew() {
    for (note, now) in [(Some(1), ""), (Some(2), OLD), (None, OLD)] {
        let mut run = Run::new(false);
        let mut heard = Some(1);
        for deleted in [false, true] {
            run.crash();
            run.app.on_matrix(MatrixEvent::DraftsCameBack {
                places: Some(vec![run.scope.clone()]),
                note: heard,
            });
            run.worker_is_back();
            run.answer();
            assert_eq!(run.composer(), if deleted { now } else { OLD }, "{note:?}");
            run.pause();
            run.key(KeyCode::Left);
            if !deleted {
                run.clear();
                heard = note;
            }
        }
        run.pause();
        assert_eq!(run.held(), now, "{note:?}");
    }
}

/// Each time the store has got drafts it says so by itself. So what the user has heard of already
/// is no news because of something that came back elsewhere, be it that no note names that: what
/// they have written on there since is there once.
#[test]
fn what_came_back_elsewhere_makes_no_news_of_what_was_heard() {
    let (here, elsewhere): (&[&str], &[&str]) = (&["!a:x"], &["!b:x"]);
    let both: &[&str] = &["!a:x", "!b:x"];
    // What two more starts of the worker say, if the store could note it, and if not.
    for starts in [
        [
            &[(here, Some(1)), (elsewhere, Some(2))][..],
            &[(both, Some(2))],
        ],
        [
            &[(here, Some(1)), (elsewhere, None)],
            &[(here, Some(1)), (elsewhere, None)],
        ],
    ] {
        let came = |run: &mut Run, rooms: &[&str], note| {
            let places = rooms.iter().map(|room| ((*room).to_owned(), None));
            run.app.on_matrix(MatrixEvent::DraftsCameBack {
                places: Some(places.collect()),
                note,
            });
        };
        let mut run = Run::new(false);
        run.crash();
        came(&mut run, here, Some(1));
        run.worker_is_back();
        run.answer();
        run.type_text(", longer");
        run.pause();
        for says in starts {
            run.crash();
            run.type_text("!");
            for (rooms, note) in says {
                came(&mut run, rooms, *note);
            }
            run.worker_is_back();
            run.answer();
            run.pause();
        }
        let now = format!("{OLD}, longer!!");
        assert_eq!((run.composer(), run.held()), (&*now, &*now), "{starts:?}");
    }
}

/// The store has kept that a draft was deleted. That is not in the file's own text, and nothing is
/// taken away from it, be it only the empty lines at its end.
#[test]
fn a_deletion_that_the_store_has_kept_leaves_the_file_as_it_is() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.key(KeyCode::Left);
    run.clear();
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    let written = run.quits_with_a_file_of_its_own("of the file\n\n", true);
    assert_eq!(written.text, "of the file\n\n");
    assert_eq!(run.keeps_the_last().len(), 1);
    assert!(run.app.take_pending_drafts_at_close().is_none());
}

/// A draft came back after a login and the user has deleted it. Then that session ends as well,
/// and its store keeps the deletion. The app remembers what it was told there, and that nobody
/// has touched it would be wrong: closed now, it does not write it into the file.
#[test]
fn a_draft_that_was_deleted_after_it_came_back_stays_deleted() {
    for (text, below_stored) in [("", false), ("of the file", false), ("of the file", true)] {
        let scope = ("!a:x".to_owned(), None);
        let mut run = Run::on(Store::default(), scope.clone());
        run.answer();
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        run.keeps_the_last();
        run.store.held.insert(scope, "it came back".to_owned());
        run.new_device_gets_the_old_drafts();
        run.answer();
        run.pause();
        assert_eq!(run.composer(), "it came back");
        run.key(KeyCode::Left);
        run.clear();
        run.pause();
        assert_eq!(run.held(), "");
        run.must_log_in_again();
        assert_eq!(run.keeps_the_last().len(), 1);
        let written = run.quits_with_a_file_of_its_own(text, below_stored);
        assert_eq!(written.text, text);
    }
}

/// The worker may answer only once somebody else has logged in. The app lets go of the draft all
/// the same, and what they are told of their own drafts stays as it is.
#[test]
fn a_late_answer_is_no_news_to_another_account() {
    let mut run = Run::new(false);
    run.answer();
    run.type_text(", longer");
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    run.app.modal = None;
    run.app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@bob:x".to_owned(),
    });
    run.app.on_matrix(MatrixEvent::Queued {
        request: None,
        queued: crate::matrix::Queued::Nothing,
        drafts: Vec::new(),
    });
    assert_eq!(run.app.drafts_here(Some(ME)).len(), 1);
    assert_eq!(run.app.unsent_in_short(true), None);
    run.keeps_the_last();
    assert_eq!(run.app.drafts_here(Some(ME)), []);
    assert_eq!(run.app.unsent_in_short(true), None);
}
