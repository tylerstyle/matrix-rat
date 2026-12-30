//! The stored draft comes while the user types, runs a command, sends or changes a message: it is there
//! afterwards, and nothing of theirs is lost.

use std::time::Duration;

use super::{OLD, Run, Way, listed};
use crate::action::Action;
use crate::app::drafts::{App, ComposeMode};
use crate::input::KeyCode;
use crate::matrix::{MatrixEvent, below_stored};
use crate::platform::Platform;

/// Whatever the user does before the stored draft comes, it is still there after that: above
/// what they wrote, or alone in the composer, and in the store as it is there; also at the
/// next start. In a room as in a thread.
fn it_stays(way: &Way) {
    for thread in [false, true] {
        // The pauses before and after the answer in which a draft is stored.
        for (before, after) in [(false, true), (true, true), (true, false)] {
            let said = format!("thread: {thread}, stored: {before} {after}");
            let mut run = Run::new(thread);
            (way.does)(&mut run);
            if before {
                run.pause();
                assert!(run.held().contains(OLD), "{said}: {}", run.held());
            }
            run.answer();
            assert_eq!(run.composer(), way.left(), "{said}");
            if after {
                run.pause();
                assert_eq!(run.held(), way.left(), "{said}");
            }
            assert_eq!(run.sent, way.sent, "{said}");
            assert_eq!(run.after_a_restart(), way.left(), "{said}");
        }

        // The answer never comes: the user quits.
        let mut run = Run::new(thread);
        (way.does)(&mut run);
        assert_eq!(run.after_a_restart(), way.left(), "{thread}: quit");

        // Or it comes when they have left the conversation.
        let mut run = Run::new(thread);
        (way.does)(&mut run);
        run.app.perform(Action::OpenRoom(1));
        run.work();
        run.answer();
        assert_eq!(run.composer(), "", "it is not for the room open now");
        assert_eq!(run.held(), way.left(), "{thread}: left");
        run.app.perform(Action::OpenRoom(0));
        if thread {
            run.app.open_thread(0);
        }
        assert_eq!(run.composer(), way.left(), "{thread}: opened again");
        // Told once: opened a second time it is what is here.
        run.answer();
        assert_eq!(run.composer(), way.left(), "{thread}: told again");
        assert_eq!(
            run.after_a_restart(),
            way.left(),
            "{thread}: quit after that"
        );
    }
}

/// A phone's keyboard corrects a word by its place in the text field: nothing is put above
/// what is written there before the typing pauses.
#[test]
fn a_stored_draft_waits_for_a_pause_in_the_browsers_field() {
    for thread in [false, true] {
        let mut run = Run::new(thread);
        run.field("quick");
        run.answer();
        run.app.on_tick();
        assert_eq!(run.composer(), "quick");
        run.field("Quick ");
        run.field("Quick send");
        run.app.on_tick();
        assert_eq!(run.composer(), "Quick send");
        run.app.after_a_pause();
        run.app.on_tick();
        run.work();
        let both = format!("{OLD}\n\nQuick send");
        assert_eq!(run.composer(), both);
        assert_eq!(run.toast(), Some("Restored saved draft above your text"));
        // As one that came at once: Enter sends what the user wrote.
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, ["Quick send"]);
        assert_eq!(run.composer(), OLD);
        assert_eq!(run.after_a_restart(), OLD);
    }
}

/// It waits only where the user types, and as long as something is written there.
#[test]
fn a_stored_draft_waits_for_nothing_else() {
    // Sent before the pause: it comes into the empty composer.
    let mut run = Run::new(false);
    run.field("quick");
    run.answer();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(
        (run.sent.as_slice(), run.composer()),
        (&["quick".to_owned()][..], "")
    );
    run.app.on_tick();
    assert_eq!(run.composer(), OLD);
    // Another conversation was opened: it is there when the user comes back.
    let mut run = Run::new(false);
    run.field("quick");
    run.answer();
    run.app.open_room(1);
    run.app.on_tick();
    assert_eq!(run.composer(), "");
    run.app.open_room(0);
    run.work();
    assert_eq!(run.composer(), format!("{OLD}\n\nquick"));
    // Typed on a keyboard with keys, as in the terminal.
    let mut run = Run::new(false);
    run.type_text("quick");
    run.answer();
    assert_eq!(run.composer(), format!("{OLD}\n\nquick"));
}

/// When it comes the screen is drawn: the empty message box, which has it now, and the room
/// list, which marks the conversation that was left. (A tick may draw for other reasons, as
/// after a room was opened. This one is asked by itself.)
#[test]
fn a_stored_draft_that_waited_is_drawn() {
    type Go = fn(&mut Run);
    let ways: [(&str, Go); 2] = [
        ("sent", |run| {
            run.key(KeyCode::Enter);
            run.work();
        }),
        ("left", |run| run.app.open_room(1)),
    ];
    for (way, go) in ways {
        for told in [false, true] {
            let mut run = Run::new(false);
            run.field("quick");
            if told {
                run.answer();
            }
            go(&mut run);
            run.app.take_dirty();
            run.app.hear_late_drafts();
            assert_eq!(run.app.take_dirty(), told, "{way}");
        }
    }
}

/// The end of the session or of its worker does not lose it.
#[test]
fn a_stored_draft_that_waits_is_there_when_the_session_ends() {
    type End = fn(&mut App);
    let ends: [End; 3] = [
        |app| app.on_worker_crashed(false),
        |app| app.on_matrix(MatrixEvent::WorkerCrashed),
        |app| app.on_matrix(MatrixEvent::SessionRestarting),
    ];
    for end in ends {
        let mut run = Run::new(false);
        run.field("quick");
        run.answer();
        assert_eq!(run.composer(), "quick");
        end(&mut run.app);
        assert_eq!(run.composer(), format!("{OLD}\n\nquick"));
    }
    // Logged in again, as a new device: nothing but the app has it.
    let mut run = Run::new(false);
    run.field("quick");
    run.answer();
    run.new_device();
    assert_eq!(run.composer(), format!("{OLD}\n\nquick"));
    // The room is gone, and comes back: it is told anew.
    let mut run = Run::new(false);
    run.field("quick");
    run.answer();
    run.app.on_matrix(MatrixEvent::Rooms(vec![listed("!b:x")]));
    assert!(run.app.drafts.late.is_empty());
}

#[test]
fn a_stored_draft_that_comes_after_a_command_was_run_stays() {
    it_stays(&Way {
        does: |run| {
            run.type_text("/poll Lunch?");
            run.key(KeyCode::Enter);
            assert!(run.app.modal.is_some(), "the poll is being written");
            run.app.modal = None;
        },
        written: "",
        sent: &[],
    });
}

/// In the browser, where the command only opens the page's own window.
#[test]
fn a_stored_draft_that_comes_after_a_file_was_asked_for_stays() {
    it_stays(&Way {
        does: |run| {
            run.app.set_platform(Platform::Browser);
            run.type_text("/upload ");
            run.key(KeyCode::Enter);
        },
        written: "",
        sent: &[],
    });
}

#[test]
fn a_stored_draft_that_comes_after_a_letter_was_typed_and_deleted_stays() {
    it_stays(&Way {
        does: |run| {
            run.type_text("x");
            run.key(KeyCode::Backspace);
        },
        written: "",
        sent: &[],
    });
}

#[test]
fn a_stored_draft_that_comes_after_a_text_was_typed_stays_above_it() {
    it_stays(&Way {
        does: |run| run.type_text("a new one"),
        written: "a new one",
        sent: &[],
    });
}

#[test]
fn a_stored_draft_that_comes_after_a_message_was_sent_stays() {
    it_stays(&Way {
        does: |run| {
            run.type_text("hello");
            run.key(KeyCode::Enter);
        },
        written: "",
        sent: &["hello"],
    });
}

/// While an earlier message is being changed the stored draft waits behind that, above what
/// was written before, and is in the composer once the change is sent.
#[test]
fn a_stored_draft_that_comes_during_an_edit_is_there_after_it() {
    for written in ["", "mine"] {
        let mut run = Run::new(false);
        run.type_text(written);
        run.app.timeline.selected = Some(1);
        run.app.perform(Action::Edit);
        assert_eq!(run.app.compose_mode, ComposeMode::Edit(1));
        run.type_text(" changed");
        run.answer();
        assert_eq!(run.composer(), "line 1 changed");
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, ["line 1 changed"]);
        assert_eq!(run.composer(), below_stored(OLD, written));
        assert_eq!(run.after_a_restart(), below_stored(OLD, written));
    }
}

/// A stored draft of nothing but empty lines (another program's) is none: nothing is said.
#[test]
fn an_empty_stored_draft_is_not_put_above_what_is_written() {
    let mut run = Run::new(false);
    run.store.held.insert(run.scope.clone(), " \n".to_owned());
    run.type_text("mine");
    run.answer();
    assert_eq!(run.composer(), "mine");
    assert_eq!(run.toast(), None);
}

/// The key that empties the composer means what the user saw there.
#[test]
fn emptying_the_composer_as_the_stored_draft_comes_leaves_that() {
    let mut run = Run::new(false);
    run.type_text("mine");
    run.answer();
    run.clear();
    assert_eq!(run.composer(), OLD);
    run.app.after_a_pause();
    run.key(KeyCode::Left);
    run.clear();
    assert_eq!(run.composer(), "");
    run.pause();
    assert_eq!(run.held(), "");
}

/// A browser's text field in which a word is being composed holds the text without the
/// draft that came, and brings that with the next letter: it is written anew.
#[test]
fn a_field_of_the_shells_own_is_written_anew_when_a_stored_draft_comes() {
    let mut run = Run::new(false);
    run.field("hel");
    let _ = run.app.take_field_stale();
    run.app
        .on_matrix(MatrixEvent::Sync(crate::matrix::SyncStatus::Synced));
    assert!(!run.app.take_field_stale(), "nothing changed there");
    run.answer();
    run.app.on_tick();
    assert!(!run.app.take_field_stale(), "not while the user types");
    run.app.after_a_pause();
    run.app.on_tick();
    assert!(run.app.take_field_stale());
    assert!(!run.app.take_field_stale(), "once");
}

/// The browser's page loads again by itself only where its new start finds what is written:
/// a stored draft that has not come yet is above it there, and one that has just come is
/// stored with it before that counts.
#[test]
fn a_page_that_loads_again_loses_neither_the_stored_draft_nor_what_is_written() {
    let both = format!("{OLD}\n\nmine");
    // Not come yet.
    let mut run = Run::new(false);
    assert!(run.app.drafts_stored(), "the store has all there is");
    run.type_text("mine");
    assert!(!run.app.drafts_stored(), "typed, not saved yet");
    run.app.save_idle_draft(Duration::ZERO);
    run.work();
    assert!(run.app.drafts_stored());
    assert_eq!(run.held(), both);
    assert_eq!(run.after_a_restart(), both);

    // It comes before what was typed is saved.
    let mut run = Run::new(false);
    run.type_text("mine");
    run.answer();
    assert_eq!(run.composer(), both);
    assert!(!run.app.drafts_stored(), "the store has only the old one");
    run.app.save_idle_draft(Duration::ZERO);
    run.work();
    assert!(run.app.drafts_stored());
    assert_eq!(run.held(), both);

    // It waits behind a command, which is no draft; or a message went without it.
    let mut run = Run::new(false);
    run.type_text("/me waves");
    run.answer();
    run.app.save_idle_draft(Duration::ZERO);
    run.work();
    assert!(!run.app.drafts_stored(), "the command is stored nowhere");
    run.clear();
    let mut run = Run::new(false);
    run.type_text("mine");
    run.answer();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!((run.composer(), run.held()), (OLD, OLD));
    assert!(run.app.drafts_stored());
}
