//! The worker crashes, the session has to be confirmed again, or it ends for good, while drafts are on
//! their way to the store or from it.

use std::time::Duration;

use super::{KEPT, ME, OLD, Run, Store};
use crate::action::Action;
use crate::input::KeyCode;
use crate::matrix::{MatrixEvent, MatrixHandle, ReauthKind, ReauthTarget};

/// A store that is empty, and stays so (a full disk).
fn takes_nothing() -> Store {
    Store {
        full: true,
        ..Store::default()
    }
}

/// Typed without a connection before the stored draft came, and deleted again: only the
/// stored one is left, also where it was kept for the worker meanwhile.
#[test]
fn a_text_typed_and_deleted_while_the_worker_is_down_does_not_come_back() {
    let mut run = Run::new(false);
    run.crash();
    run.type_text("mine");
    run.app.save_idle_draft(Duration::ZERO);
    run.clear();
    run.app.save_idle_draft(Duration::ZERO);
    run.worker_is_back();
    assert_eq!(run.held(), OLD);
    run.answer();
    assert_eq!(run.composer(), OLD);

    // Nor from the file of a quit.
    let mut run = Run::new(false);
    run.crash();
    run.type_text("mine");
    run.app.save_idle_draft(Duration::ZERO);
    run.clear();
    let file = run.app.take_unsaved_drafts_for_quit();
    let kept = file.map(|file| file.drafts).unwrap_or_default();
    assert!(kept.iter().all(|draft| draft.text.is_empty()), "{kept:?}");
}

/// The worker goes before it has answered, and with it what it was asked to store. Started
/// again it tells the draft, with or without what went below it, and it is there once.
#[test]
fn a_worker_restarted_before_the_stored_draft_came_loses_neither() {
    for stored in [false, true] {
        for more in ["", " and more"] {
            let mut run = Run::new(false);
            run.type_text("mine");
            run.app.save_idle_draft(Duration::ZERO);
            if stored {
                run.work();
                assert_eq!(run.held(), format!("{OLD}\n\nmine"));
            }
            run.crash();
            run.type_text(more);
            run.app.save_idle_draft(Duration::ZERO);
            run.worker_is_back();
            assert!(run.held().contains(OLD), "{}", run.held());
            run.answer();
            // Written on after the store had it, it is a text of its own there: the worker
            // that knew which part is the user's is gone. Twice is better than not at all.
            let both = match (stored, more) {
                (true, " and more") => format!("{OLD}\n\nmine\n\nmine and more"),
                _ => format!("{OLD}\n\nmine{more}"),
            };
            assert_eq!(run.composer(), both, "stored: {stored}");
            run.pause();
            assert_eq!(run.held(), both, "stored: {stored}");
        }
    }
}

/// Seen and deleted, it does not come back with a restarted worker, nor after the session
/// was confirmed again, whether the store had taken that or not.
#[test]
fn a_stored_draft_seen_and_deleted_stays_gone_over_a_restart_of_the_worker() {
    let seen_and_deleted = || {
        let mut run = Run::new(false);
        run.answer();
        assert_eq!(run.composer(), OLD);
        run.pause();
        run.key(KeyCode::Left);
        run.clear();
        run
    };
    let mut run = seen_and_deleted();
    run.crash();
    run.app.save_idle_draft(Duration::ZERO);
    run.worker_is_back();
    assert_eq!(run.held(), "");
    run.answer();
    assert_eq!(run.composer(), "");

    // The session ends before the store was told.
    let mut run = seen_and_deleted();
    run.soft_logout();
    assert_eq!(run.held(), "");
    run.answer();
    assert_eq!(run.composer(), "");

    // Written over, and the session ends.
    let mut run = seen_and_deleted();
    run.type_text("new");
    run.soft_logout();
    run.answer();
    assert_eq!(run.composer(), "new");
    assert_eq!(run.held(), "new");
}

/// A session that ends (and is confirmed again) before the stored draft came: what was
/// written goes below it.
#[test]
fn a_session_confirmed_again_before_the_stored_draft_came_keeps_both() {
    let mut run = Run::new(false);
    run.type_text("mine");
    run.soft_logout();
    assert_eq!(run.held(), format!("{OLD}\n\nmine"));
    run.answer();
    assert_eq!(run.composer(), format!("{OLD}\n\nmine"));
    assert_eq!(run.after_a_restart(), format!("{OLD}\n\nmine"));
}

/// A draft stored a while before the session had to be confirmed again is shown after that.
/// Before, the composer was empty, and the store was emptied with it when the room was left.
#[test]
fn a_draft_stored_long_before_the_session_is_confirmed_again_is_shown() {
    let mut run = Run::new(false);
    run.answer();
    run.type_text("!");
    run.pause();
    let text = format!("{OLD}!");
    assert_eq!(run.held(), text);
    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.soft_logout();
    run.answer();
    assert_eq!(run.composer(), text);
    run.app.perform(Action::OpenRoom(1));
    run.work();
    assert_eq!(run.held(), text);
}

/// The store refuses a draft (a full disk) of a conversation that is not open any more: it is
/// there after a new login, in the file of a quit, and also where the refusal comes only as
/// the app closes.
#[test]
fn a_draft_the_store_has_refused_is_kept_for_the_next_session() {
    let written = format!("{OLD}!");
    let refused = |heard: bool| {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.type_text("!");
        run.store.full = true;
        run.app.perform(Action::OpenRoom(1));
        if heard {
            run.work();
        }
        run
    };
    let mut run = refused(true);
    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.store.full = false;
    run.soft_logout();
    assert_eq!(run.held(), written);

    // Refused in the open conversation, and there is nothing left of it: the store still
    // holds what the user has deleted.
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.store.full = true;
    run.key(KeyCode::Left);
    run.clear();
    run.pause();
    run.store.full = false;
    run.soft_logout();
    assert_eq!(run.held(), "");

    let mut run = refused(true);
    let kept = run.quit_file().expect("the store does not have it");
    assert_eq!((kept.text, kept.below_stored), (written.clone(), false));

    let mut run = refused(false);
    assert!(run.quit_file().is_none(), "it is on its way to the store");
    run.app.shut_down_worker();
    run.work();
    let file = run.app.take_pending_drafts_at_close().expect("refused");
    assert_eq!(file.drafts.len(), 1);
    assert_eq!(file.drafts[0].text, written);
}

/// Typed without a connection and deleted again, and the conversation left: the draft of
/// before is there, with nothing kept of what was typed.
#[test]
fn a_draft_written_on_and_put_right_without_a_connection_is_as_before() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.crash();
    run.type_text("x");
    run.app.save_idle_draft(Duration::ZERO);
    run.key(KeyCode::Backspace);
    run.app.save_idle_draft(Duration::ZERO);
    run.app.perform(Action::OpenRoom(1));
    run.worker_is_back();
    assert_eq!(run.held(), OLD);
    assert_eq!(run.after_a_restart(), OLD);
}

/// Something was typed and deleted without a connection, and the conversation left. The new
/// worker tells the stored draft before the session is there: it stays in the store.
#[test]
fn a_stored_draft_told_before_the_session_is_back_is_not_deleted() {
    let mut run = Run::new(false);
    run.crash();
    run.type_text("mine");
    run.app.save_idle_draft(Duration::ZERO);
    run.clear();
    run.app.save_idle_draft(Duration::ZERO);
    let (handle, commands) = MatrixHandle::for_test();
    run.app.attach_worker(handle);
    run.commands = commands;
    run.app.perform(Action::OpenRoom(1));
    run.answer();
    let user_id = ME.to_owned();
    run.app.on_matrix(MatrixEvent::LoggedIn { user_id });
    run.work();
    assert_eq!(run.held(), OLD);
    assert_eq!(run.after_a_restart(), OLD);
}

/// The session ends for good, and its store goes with it: the drafts the app was told of are
/// all there is of them. They are there after a new login, and in the file of a quit before
/// that; what was deleted in the last moment is not.
#[test]
fn a_session_that_ends_for_good_takes_no_draft_with_it() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.new_device();
    assert_eq!((run.composer(), run.held()), (OLD, OLD));

    // Of a conversation that was left.
    let mut run = Run::new(false);
    run.answer();
    run.app.perform(Action::OpenRoom(1));
    run.new_device();
    assert_eq!(run.held(), OLD);

    // Written long ago.
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.type_text("!");
    run.pause();
    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    let kept = run.quit_file().expect("nothing else has it");
    assert_eq!(kept.text, format!("{OLD}!"));

    // Deleted, and the store was not told yet. The drafts file has it still, or never had.
    for of_the_file in [false, true] {
        let mut run = Run::new(false);
        if of_the_file {
            run = Run::with_file(takes_nothing(), run.scope.clone(), &[(KEPT, false)]);
            run.pause();
            assert!(!run.file_goes(), "the store has not taken it");
            run.store.full = false;
        } else {
            run.answer();
            run.pause();
        }
        run.key(KeyCode::Left);
        run.clear();
        assert_eq!(run.composer(), "");
        run.new_device();
        assert_eq!((run.composer(), run.held()), ("", ""), "{of_the_file}");
        assert_eq!(run.file_goes(), of_the_file);
        assert!(run.quit_file().is_none(), "{of_the_file}");
    }
}

/// A draft is deleted, and the session ends for good before the store was told: that is gone,
/// so nothing is kept to delete there. Not for a quit to write, nor for the drafts file to wait
/// for, be it the draft of the open conversation or of one that was left.
#[test]
fn a_draft_deleted_as_its_store_goes_leaves_no_empty_one_behind() {
    for of_the_file in [false, true] {
        for left in [false, true] {
            let ended = || {
                let mut run = Run::new(false);
                if of_the_file {
                    run = Run::with_file(takes_nothing(), run.scope.clone(), &[(KEPT, false)]);
                    run.pause();
                } else {
                    run.answer();
                    run.pause();
                }
                run.key(KeyCode::Left);
                run.clear();
                assert_eq!(run.composer(), "");
                if left {
                    run.app.perform(Action::OpenRoom(1));
                }
                run.app.on_matrix(MatrixEvent::NeedLogin { reason: None });
                run
            };
            let said = format!("of the file: {of_the_file}, left: {left}");
            let kept = &ended().app.offline_drafts;
            let bucket = kept.by_owner.get(ME);
            assert!(bucket.is_none() && kept.file_waits.is_empty(), "{said}");
            assert_eq!(ended().file_goes(), of_the_file, "{said}");
            assert!(ended().quit_file().is_none(), "{said}");
        }
    }
}

/// The connection stops, and as it is back the session has ended: with the password asked for,
/// for good, or with a store that cannot be opened. What the user deleted or put right in the
/// last moment is not brought back by what was kept for the connection.
#[test]
fn a_text_taken_away_just_before_the_session_ends_without_a_worker_stays_away() {
    let ends: [fn() -> MatrixEvent; 3] = [
        || MatrixEvent::NeedLogin { reason: None },
        || MatrixEvent::Blocked {
            hold: crate::matrix::Hold::Unreadable,
            reason: "not now".into(),
        },
        || MatrixEvent::NeedReauth {
            target: ReauthTarget {
                homeserver: "https://example.org".into(),
                user_id: ME.into(),
                device_id: "DEV1".into(),
                kind: ReauthKind::Password,
                client_id: None,
            },
            reason: "session expired".into(),
        },
    ];
    for end in ends {
        let for_good = matches!(end(), MatrixEvent::NeedLogin { .. });
        let said = format!("{:?}", end());

        // Stored just before the connection stopped, or long before, and deleted since.
        for long_ago in [false, true] {
            let mut run = Run::new(false);
            run.answer();
            run.type_text("!");
            run.pause();
            if long_ago {
                run.app
                    .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
            }
            run.crash();
            run.clear();
            assert_eq!(run.composer(), "");
            run.session_ends_after_a_crash(end());
            let there = (run.composer(), run.held());
            assert_eq!(there, ("", ""), "{said}, long ago: {long_ago}");
            assert!(run.quit_file().is_none(), "{said}");
        }

        // Written on without a connection, and put right again.
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.crash();
        run.type_text(" w1");
        run.pause();
        run.take_back(3);
        run.session_ends_after_a_crash(end());
        assert_eq!((run.composer(), run.held()), (OLD, OLD), "{said}");

        // The user was not shown what the store holds.
        let mut run = Run::new(false);
        run.crash();
        run.type_text("w1");
        run.pause();
        run.take_back(2);
        run.session_ends_after_a_crash(end());
        let left = if for_good { "" } else { OLD };
        assert_eq!((run.composer(), run.held()), (left, left), "{said}");

        // What is still there is kept.
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.crash();
        run.type_text(" w1");
        run.pause();
        run.type_text(" w2");
        run.session_ends_after_a_crash(end());
        let kept = format!("{OLD} w1 w2");
        assert_eq!((run.composer(), run.held()), (&*kept, &*kept), "{said}");
    }

    // Written below a draft the user was not shown, and stored long before: the store is gone,
    // and with it all there was of the two.
    let mut run = Run::new(false);
    run.type_text("w1");
    run.pause();
    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.crash();
    run.take_back(2);
    run.session_ends_after_a_crash(ends[0]());
    assert_eq!((run.composer(), run.held()), ("", ""));
}
