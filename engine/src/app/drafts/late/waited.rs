//! Messages that still waited to be sent when a session ended are drafts in the store of the next one
//! (`matrix::waited`). What the app has of its own goes below them.

use super::{KEPT, ME, OLD, Run, Store};
use crate::app::drafts::PendingDraft;
use crate::input::KeyCode;
use crate::matrix::MatrixEvent;

const WAITED: &str = "it waited to be sent";

/// The store of a new session has messages that waited, of which the user has written the last
/// one again before they heard of that: they had missed it. None of them is given for what the
/// session before was told.
#[test]
fn what_waited_stays_though_the_user_has_written_the_last_of_it_again() {
    for waited in ["first\n\nsecond", "second"] {
        for quits in [false, true] {
            let case = format!("{waited:?} {quits}");
            let mut run = Run::on(Store::default(), ("!a:x".to_owned(), None));
            run.new_device_with(waited);
            run.type_text("second");
            run.pause();
            assert_eq!(run.held(), waited, "{case}");
            run.answer();
            assert_eq!(run.composer(), waited, "{case}");
            if quits {
                run.must_log_in_again();
                let left = run.quit_before_the_file_is_read(&[("of the file", false)]);
                let [(text, below_stored)] = &left[..] else {
                    panic!("one draft: {left:?}");
                };
                // (Below what the store has, which is not lost with that.)
                let there = crate::app::drafts::holds(text, waited) || *below_stored;
                assert!(
                    there && crate::app::drafts::holds(text, "of the file"),
                    "{left:?}"
                );
            } else {
                run.pause();
                assert_eq!((run.composer(), run.held()), (waited, waited), "{case}");
            }
        }
    }
}

/// A session that ends for good as well hands on what came back and is still there. It is the
/// same text, and is there once, also with something else that waited above it. What the user
/// has taken away, and does not wait any more, is not there.
#[test]
fn what_waited_is_there_once_after_a_second_end() {
    let more = "and so did this";
    let again = format!("{more}\n\n{WAITED}");
    for (second, taken_away) in [
        (WAITED, true),
        (&*again, true),
        (more, true),
        (WAITED, false),
        (&*again, false),
    ] {
        let case = format!("{second:?} {taken_away}");
        let mut run = Run::on(Store::default(), ("!a:x".to_owned(), None));
        run.new_device_with(WAITED);
        run.answer();
        assert_eq!(run.composer(), WAITED);
        run.pause();
        if taken_away {
            // The user has seen it, and the store does not hear of this any more.
            run.key(KeyCode::Left);
            run.clear();
            assert_eq!(run.composer(), "");
        }
        run.new_device_with(second);
        run.answer();
        assert_eq!(run.composer(), second, "{case}");
        run.pause();
        assert_eq!((run.composer(), run.held()), (second, second), "{case}");
    }
}

/// The store of a session that goes on gets drafts, too, when an old one opens only at a later
/// start of the worker. The app has read its draft by then, and changes it: that takes the
/// place of nothing the user has not seen.
#[test]
fn what_comes_back_at_a_later_start_of_the_worker_is_not_written_over() {
    let above = |text: &str| format!("{WAITED}\n\n{text}");
    for (asked_again, more) in [
        (false, ""),
        (false, ", longer"),
        (true, ""),
        (true, ", longer"),
    ] {
        let case = format!("{asked_again} {more:?}");
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        if asked_again {
            run.must_log_in_again();
        } else {
            run.crash();
            run.type_text(more);
        }
        run.store.first.clear();
        run.store.held.insert(run.scope.clone(), above(OLD));
        run.app.on_matrix(MatrixEvent::DraftsCameBack {
            places: Some(vec![run.scope.clone()]),
            note: Some(1),
        });
        if asked_again {
            run.log_in();
        } else {
            run.worker_is_back();
        }
        run.answer();
        if asked_again {
            run.type_text(more);
        }
        run.pause();
        assert!(
            run.composer().starts_with(WAITED),
            "{case}: {}",
            run.composer()
        );
        assert!(run.composer().ends_with(&format!("{OLD}{more}")), "{case}");
        assert_eq!(run.held(), run.composer(), "{case}");
    }
}

/// So it is with the drafts file, which an earlier run has written with the stored draft in
/// view, but without what came back since.
#[test]
fn a_drafts_file_from_before_drafts_came_back_replaces_nothing() {
    for known in [false, true] {
        let store = Store {
            held: [(("!a:x".to_owned(), None), WAITED.to_owned())].into(),
            ..Store::default()
        };
        let mut run = Run::on(store, ("!a:x".to_owned(), None));
        run.must_log_in_again();
        // (Or the store cannot tell where.)
        let places = known.then(|| vec![run.scope.clone()]);
        run.app
            .on_matrix(MatrixEvent::DraftsCameBack { places, note: None });
        run.finds_file(&[(KEPT, false)]);
        run.log_in();
        run.work();
        run.answer();
        run.pause();
        let both = format!("{WAITED}\n\n{KEPT}");
        assert_eq!((run.composer(), run.held()), (&*both, &*both), "{known}");
    }
}

/// The app keeps the draft of a conversation over the end of a session, and what waited there
/// to be sent is a draft in the new store by then. The user has not seen it there, whatever
/// they saw of the store before: theirs goes below it, also if the session was first to be
/// confirmed again.
#[test]
fn a_draft_kept_over_the_end_goes_below_what_waited_to_be_sent() {
    for thread in [false, true] {
        for stored in [false, true] {
            for asked_again_first in [false, true] {
                let case = format!("{thread} {stored} {asked_again_first}");
                let mut run = Run::new(thread);
                run.answer();
                run.type_text(", longer");
                if stored {
                    run.pause();
                }
                if asked_again_first {
                    run.must_log_in_again();
                }
                run.new_device_with(WAITED);
                let both = format!("{WAITED}\n\n{OLD}, longer");
                assert_eq!(run.held(), both, "{case}");
                run.answer();
                assert_eq!(run.composer(), both, "{case}");
                assert_eq!(run.after_a_restart(), both, "{case}");
            }
        }
    }
}

/// The same through the drafts file, whichever run reads it: the one that logs in, or, as that
/// one ended before, the next.
#[test]
fn a_draft_the_file_kept_over_the_end_goes_below_what_waited_to_be_sent() {
    let both = format!("{WAITED}\n\n{OLD}, longer");
    for (stored, next_run_reads) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut run = Run::new(false);
        run.answer();
        run.type_text(", longer");
        if stored {
            run.pause();
        }
        run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let kept = run.quit_file().expect("the text is kept");

        let file = [(&*kept.text, kept.below_stored)];
        let mut next = Run::not_logged_in(Store::default(), run.scope.clone());
        if next_run_reads {
            next.new_device_with(WAITED);
            let mut store = std::mem::take(&mut next.store);
            store.first.clear();
            next = Run::with_file(store, run.scope.clone(), &file);
        } else {
            next.finds_file(&file);
            next.new_device_with(WAITED);
        }
        next.work();
        assert_eq!(next.held(), both, "{stored} {next_run_reads}");
        next.answer();
        assert_eq!(next.composer(), both, "{stored} {next_run_reads}");
        assert_eq!(next.after_a_restart(), both, "{stored} {next_run_reads}");
    }
}

/// A file from before the end (or of 1.9.3, which wrote it so over the end) has its text as
/// what the user made of the stored draft. That store is gone: the text takes the place of
/// nothing in the new one, whether the app reads it at the login or writes it back at a quit.
#[test]
fn a_drafts_file_from_before_the_end_replaces_nothing_in_the_new_store() {
    let both = format!("{WAITED}\n\n{KEPT}");
    let mut run = Run::new(false);
    run.finds_file(&[(KEPT, false)]);
    run.new_device_with(WAITED);
    assert_eq!(run.held(), both);
    run.answer();
    assert_eq!(run.composer(), both);
    assert_eq!(run.after_a_restart(), both);

    // It is not read before the quit.
    let mut run = Run::new(false);
    run.new_device_with(WAITED);
    run.answer();
    run.must_log_in_again();
    let left = run.quit_before_the_file_is_read(&[(KEPT, false)]);
    assert_eq!(left, [(KEPT.to_owned(), true)]);

    // Nor as that session has ended for good, too.
    let mut run = Run::new(false);
    run.finds_file(&[(KEPT, false)]);
    run.new_device_with(WAITED);
    run.answer();
    run.new_device_with("and so did this");
    run.answer();
    run.pause();
    let all = format!("and so did this\n\n{both}");
    assert_eq!((run.composer(), run.held()), (&*all, &*all));

    // Nor in the next run, if this one is killed before the store has taken it (which takes
    // nothing for a room the client does not know yet).
    for merged_first in [false, true] {
        let store = Store {
            full: true,
            ..Store::default()
        };
        let mut run = Run::not_logged_in(store, ("!a:x".to_owned(), None));
        run.finds_file(&[(KEPT, false)]);
        if merged_first {
            run.log_in();
            run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        } else {
            run.new_device_with(WAITED);
        }
        let left = run.app.take_pending_drafts_left();
        let left = left.expect("the file is written anew").drafts;
        let left: Vec<_> = left.iter().map(|it| (&*it.text, it.below_stored)).collect();
        assert_eq!(left, [(KEPT, true)], "{merged_first}");
    }

    let mut run = Run::new(false);
    run.crash();
    let draft = PendingDraft {
        room_id: "!a:x".to_owned(),
        thread: None,
        text: KEPT.to_owned(),
        below_stored: false,
    };
    run.app.restore_and_flush_pending_drafts(ME, vec![draft]);
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    let kept = run.quit_file().expect("the text is kept");
    assert!(kept.below_stored);
}
