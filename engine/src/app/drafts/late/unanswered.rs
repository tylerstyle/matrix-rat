//! A draft was handed to the worker, and the session ends before that says what became of it. Nobody
//! says it later: the app has the draft still, and waits for no answer once there is a session again.

use std::time::Duration;

use super::{ME, OLD, Run, Store, listed};
use crate::action::{Action, Pane};
use crate::matrix::{MatrixCmd, MatrixEvent};

const BOB: &str = "@bob:x";

impl Run {
    /// Room `!a:x` or a thread in it is open, and the store was given its draft, which is this now.
    /// Nobody does anything about that.
    fn unanswered(thread: bool) -> (Self, String) {
        let mut run = Self::new(thread);
        run.answer();
        run.pause();
        run.type_text("!");
        run.app.save_idle_draft(Duration::ZERO);
        assert_eq!(run.is_given(), [format!("{OLD}!")]);
        assert!(!run.app.drafts_stored());
        (run, format!("{OLD}!"))
    }

    /// The drafts the worker is given, all of which get lost there.
    fn is_given(&mut self) -> Vec<String> {
        let commands = std::iter::from_fn(|| self.commands.try_recv().ok());
        let saves = commands.filter_map(|command| {
            let command = match command {
                MatrixCmd::InThread { command, .. } => *command,
                command => command,
            };
            match command {
                MatrixCmd::SaveDraft { text, .. } => Some(text),
                _ => None,
            }
        });
        saves.collect()
    }

    fn is_blocked(&mut self) {
        self.app.on_matrix(MatrixEvent::Blocked {
            hold: crate::matrix::Hold::Unreadable,
            reason: String::new(),
        });
        self.app.modal = None;
        assert_eq!(self.is_given(), Vec::<String>::new());
    }

    /// The user writes on for a while, with pauses, and each one is stored.
    fn writes_on(&mut self) {
        for _ in 0..2 {
            self.type_text(" more");
            self.app.save_idle_draft(Duration::ZERO);
            self.work();
            assert_eq!(self.held(), self.composer());
        }
    }
}

/// The password is asked for. The worker drops what it was given before that, and says then that the
/// store has the last of the draft; or it does not come to that.
#[test]
fn after_a_password_a_draft_is_stored_though_nobody_has_answered_before() {
    for (thread, kept) in [(false, true), (true, true), (false, false), (true, false)] {
        let (mut run, draft) = Run::unanswered(thread);
        run.must_log_in_again();
        match kept {
            true => drop(run.keeps_the_last()),
            false => drop(run.last_drafts()),
        }
        assert_eq!(run.app.drafts_stored(), kept, "{thread}");
        run.log_in();
        run.work();
        run.answer();
        run.pause();
        assert_eq!((run.composer(), run.held()), (&*draft, &*draft));
        assert!(run.app.drafts_stored(), "{thread} {kept}");
        run.writes_on();
        assert_eq!(run.held(), format!("{draft} more more"));
        assert!(run.app.drafts_stored(), "{thread} {kept}");
        assert_eq!(run.after_a_restart(), format!("{draft} more more"));
    }
}

/// The store cannot be opened, and somebody else logs in, who is in the same room. Theirs is stored
/// as ever. The first one's draft is here alone meanwhile, and goes to their store later.
#[test]
fn another_account_has_its_drafts_stored_though_nobody_has_answered_the_one_before() {
    let (mut run, draft) = Run::unanswered(false);
    run.is_blocked();
    let first = std::mem::take(&mut run.store);

    let logs_in = |run: &mut Run, who: &str| {
        run.app.on_matrix(MatrixEvent::LoggedIn {
            user_id: who.to_owned(),
        });
        let rooms = vec![listed("!a:x"), listed("!b:x")];
        run.app.on_matrix(MatrixEvent::Rooms(rooms));
        run.app.perform(Action::Focus(Pane::Composer));
        run.app.after_a_pause();
        run.work();
    };
    logs_in(&mut run, BOB);
    assert_eq!((run.composer(), run.held()), ("", ""));
    run.writes_on();
    assert_eq!(run.held(), " more more");
    assert!(!run.app.drafts_stored(), "the first one's is only here");

    run.app
        .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
    run.is_blocked();
    run.store = Store {
        held: first.held,
        ..Store::default()
    };
    logs_in(&mut run, ME);
    assert_eq!((run.composer(), run.held()), (&*draft, &*draft));
    assert!(run.app.drafts_stored());
    run.writes_on();
    assert!(run.app.drafts_stored());
}

/// The app is closed without a worker: what the store has never answered to goes into the file,
/// however long ago it was given that, for it may not be there.
#[test]
fn a_draft_nobody_has_answered_is_in_the_file_of_a_quit_however_old_it_is() {
    for blocked in [false, true] {
        let (mut run, draft) = Run::unanswered(false);
        run.app
            .age_sent_draft_for_test("!a:x", Duration::from_secs(60));
        match blocked {
            true => run.is_blocked(),
            false => run.crash(),
        }
        let kept = run.quit_file().expect("nobody has said that it is stored");
        assert_eq!(kept.text, draft, "{blocked}");
    }
}

/// A session begins, and nobody has said that the one before it ended: that one's store may not
/// have the draft, so it is given it again.
#[test]
fn a_draft_nobody_has_answered_goes_to_the_store_again_as_a_session_begins() {
    let (mut run, draft) = Run::unanswered(false);
    run.app.on_matrix(MatrixEvent::LoggedIn {
        user_id: ME.to_owned(),
    });
    assert!(!run.app.drafts_stored());
    run.work();
    assert_eq!(run.held(), draft);
    assert!(run.app.drafts_stored());
}

/// The store has refused a draft, and the session begins anew: the store is given it once, and that
/// is all there is to do, in the conversation that is open and in another one.
#[test]
fn a_refused_draft_is_given_to_the_store_of_a_new_session_once() {
    for elsewhere in [false, true] {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.store.full = true;
        run.type_text("!");
        run.pause();
        if elsewhere {
            run.app.perform(Action::OpenRoom(1));
            run.work();
        }
        assert_eq!(run.held(), OLD);
        run.store.full = false;
        run.app.on_matrix(MatrixEvent::SessionRestarting);
        // (Without a worker the next try goes to what is kept here.)
        run.app.save_idle_draft(Duration::ZERO);
        assert_eq!(run.is_given(), Vec::<String>::new());
        let save = |run: &mut Run| {
            run.app.on_matrix(MatrixEvent::LoggedIn {
                user_id: ME.to_owned(),
            });
            run.app.save_idle_draft(Duration::ZERO);
        };
        save(&mut run);
        assert_eq!(run.is_given(), [format!("{OLD}!")], "{elsewhere}");
        // The same once more, and it is stored.
        run.app.on_matrix(MatrixEvent::SessionRestarting);
        save(&mut run);
        run.work();
        assert_eq!(run.held(), format!("{OLD}!"));
        assert!(run.app.drafts_stored(), "{elsewhere}");
        run.app.save_idle_draft(Duration::ZERO);
        assert_eq!(run.is_given(), Vec::<String>::new(), "{elsewhere}");
    }
}
