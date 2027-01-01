//! A draft goes aside while a command stands in the message box, above all `/upload`, below which a
//! caption is written. It is back once the command is gone.

use super::{OLD, Run, another_room, begun_for_the_chat};
use crate::action::{Action, Pane};
use crate::app::drafts::ComposeMode;
use crate::input::{InputEvent, KeyCode};
use crate::model::{ItemRef, Message};
use crate::platform::Platform;

/// `/upload` right behind a draft that has just come: that is in the composer once the
/// command is done, or given up.
#[test]
fn a_stored_draft_is_back_after_an_upload_command_typed_as_it_came() {
    // The browser, where the command opens the page's own window.
    let mut run = Run::new(false);
    run.app.set_platform(Platform::Browser);
    run.answer();
    run.type_text("/upload ");
    run.key(KeyCode::Enter);
    assert_eq!(run.composer(), OLD);
    run.work();
    assert_eq!(run.after_a_restart(), OLD);

    // The terminal, where the file is looked for meanwhile, and here is not found.
    let mut run = Run::new(false);
    run.answer();
    run.type_text("/upload notes.txt");
    run.key(KeyCode::Enter);
    assert_eq!(run.composer(), "/upload notes.txt");
    run.key(KeyCode::Esc);
    assert_eq!(run.composer(), OLD);
}

/// Where a message cannot go, the user is told why, and nothing else; what they wrote is
/// where it was, below the draft that has just come.
#[test]
fn why_a_message_cannot_go_is_said_also_as_a_stored_draft_comes() {
    // No connection.
    let mut run = Run::new(false);
    run.type_text("hello");
    run.answer();
    run.app.on_worker_crashed(true);
    run.key(KeyCode::Enter);
    assert_eq!(run.toast(), Some("Not connected; your message is kept"));
    assert_eq!(run.composer(), format!("{OLD}\n\nhello"));

    // The message it answers was not sent yet.
    let mut run = Run::new(false);
    run.app.rooms[0].messages[1].item = None;
    run.type_text("hello");
    run.app.compose_mode = ComposeMode::Reply(1);
    run.answer();
    run.key(KeyCode::Enter);
    assert_eq!(run.toast(), Some("That message has not been sent yet"));
    assert_eq!(run.composer(), format!("{OLD}\n\nhello"));

    // A command nobody knows: it stays to be put right, the draft comes back after it.
    let mut run = Run::new(false);
    run.answer();
    run.type_text("/nonsense");
    run.key(KeyCode::Enter);
    assert_eq!(run.composer(), "/nonsense");
    let said = run.toast().expect("it is said").to_owned();
    assert!(said.contains("/nonsense"), "{said}");
    run.key(KeyCode::Esc);
    assert_eq!(run.composer(), OLD);

    // Nothing of it was sent, and once it can go it goes alone.
    let mut run = Run::new(false);
    run.type_text("hello");
    run.answer();
    run.crash();
    run.key(KeyCode::Enter);
    run.worker_is_back();
    assert_eq!(run.sent, Vec::<String>::new());
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["hello"]);
    assert_eq!(run.composer(), OLD);
}

/// A draft was put aside for a command, and the conversation left with that. The stored one,
/// or that of the drafts file, comes above what is aside.
#[test]
fn a_draft_for_a_conversation_left_with_a_command_goes_above_what_is_aside_there() {
    for of_the_file in [false, true] {
        for command in ["/poll ", "/upload "] {
            let mut run = Run::new(false);
            if of_the_file {
                run.store.held.clear();
                run.answer();
            }
            run.type_text("mine");
            run.app.stash_draft_for_command(command);
            run.type_text("x");
            run.app.perform(Action::OpenRoom(1));
            run.pause();
            match of_the_file {
                true => run.worker_is_back_with_file(&[(OLD, false)]),
                false => run.answer(),
            }
            run.app.perform(Action::OpenRoom(0));
            run.app.perform(Action::Focus(Pane::Composer));
            run.app.after_a_pause();
            assert_eq!(run.composer(), format!("{command}x"));
            run.key(KeyCode::Esc);
            let said = format!("{command}, of the file: {of_the_file}");
            assert_eq!(run.composer(), format!("{OLD}\n\nmine"), "{said}");
        }
    }
}

/// The stored draft comes as the caption of an `/upload` that is being written, and the key
/// that empties the composer is pressed in that moment: the draft was not meant.
#[test]
fn emptying_an_upload_command_as_the_stored_draft_comes_leaves_that() {
    let mut run = Run::new(false);
    run.type_text("/upload photo");
    run.answer();
    run.clear();
    assert_eq!(run.composer(), OLD);
    run.pause();
    assert_eq!(run.held(), OLD);

    // In view now, it goes with the next one.
    run.clear();
    assert_eq!(run.composer(), "");
    run.pause();
    assert_eq!(run.held(), "");
}

/// With a text below it a command is not run: what to do is said, and nothing is taken away.
#[test]
fn an_upload_command_with_a_text_below_it_says_why_it_does_not_run() {
    let mut run = another_room();
    run.app.perform(Action::OpenRoom(1));
    run.answer();
    run.pause();
    run.clear();
    run.type_text("/upload photo");
    run.app.perform(Action::OpenRoom(0));
    run.pause();
    begun_for_the_chat(&mut run, "hello ann");
    run.pause();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.composer(), "/upload photo\n\nhello ann");
    assert_eq!((run.sent.len(), run.captions.len()), (0, 0));
    let said = run.toast().unwrap_or_default();
    assert!(said.contains("the text below it"), "{said}");
}

/// Nothing that waits for a command is out of reach once that is none any more, however it
/// came to that: it is above what is written, stays stored all the while, and is not sent
/// unseen if it had only just come.
#[test]
fn a_draft_that_waits_for_an_upload_is_back_once_that_is_no_command_any_more() {
    type Way = (&'static str, fn(&mut Run), &'static str);
    let ways: [Way; 6] = [
        (
            "a text typed below it",
            |run| {
                run.app.perform(Action::Newline);
                run.app.perform(Action::Newline);
                run.type_text("hello");
            },
            "/upload photo\n\nhello",
        ),
        (
            "a pasted text with two paragraphs",
            |run| run.app.on_event(InputEvent::Paste(" x\n\nhello".into())),
            "/upload photo x\n\nhello",
        ),
        (
            "taken away, and another text",
            |run| {
                run.take_back("/upload photo".len());
                run.pause();
                run.type_text("hello");
            },
            "hello",
        ),
        (
            "half taken away",
            |run| {
                run.take_back("ad photo".len());
                run.pause();
                run.take_back("/uplo".len());
                run.type_text("hello");
            },
            "hello",
        ),
        (
            "without its slash",
            |run| {
                run.app.composer.set_text_with_cursor("/upload photo", 0);
                run.key(KeyCode::Delete);
            },
            "upload photo",
        ),
        (
            "another command, taken away as well",
            |run| {
                run.take_back("/upload photo".len());
                run.type_text("/me");
                run.pause();
                run.take_back("/me".len());
                run.type_text("hello");
            },
            "hello",
        ),
    ];
    for (name, way, below) in ways {
        for came_late in [false, true] {
            for thread in [false, true] {
                let why = format!("{name}, came late: {came_late}, thread: {thread}");
                let mut run = Run::new(thread);
                if came_late {
                    run.type_text("/upload photo");
                    run.answer();
                } else {
                    run.answer();
                    run.pause();
                    run.app.perform(Action::Attach);
                    run.type_text("photo");
                }
                assert_eq!(run.composer(), "/upload photo", "{why}");
                assert_eq!(run.held(), OLD, "{why}");
                way(&mut run);
                let both = format!("{OLD}\n\n{below}");
                assert_eq!(run.composer(), both, "{why}");
                if came_late {
                    // (An `/upload` with a text below it is not run at all.)
                    run.key(KeyCode::Enter);
                    run.work();
                    assert!(run.sent.iter().all(|sent| sent == below), "{why}");
                    assert!(run.app.draft_text(&run.scope).starts_with(OLD), "{why}");
                } else {
                    run.pause();
                    assert_eq!(run.held(), both, "{why}");
                    assert_eq!(run.after_a_restart(), both, "{why}");
                }
            }
        }
    }
}

/// While the command is taken away, letter by letter, the draft stays in the store; and it is
/// in the message box again after Esc, or after the conversation was left.
#[test]
fn a_draft_is_stored_all_the_while_a_command_above_it_is_taken_away() {
    for thread in [false, true] {
        for escape in [false, true] {
            let mut run = Run::new(thread);
            run.answer();
            run.pause();
            run.app.perform(Action::Attach);
            for _ in 0.."/upload ".len() {
                run.take_back(1);
                run.pause();
                assert_eq!(run.held(), OLD);
                assert!(
                    !run.composer().contains(OLD),
                    "another Backspace is for that"
                );
            }
            if escape {
                run.key(KeyCode::Esc);
            } else {
                run.app.perform(Action::OpenRoom(1));
                run.app.perform(Action::OpenRoom(0));
                if thread {
                    run.app.rooms[0].messages = vec![Message {
                        item: Some(ItemRef::Event("$e0".to_owned())),
                        ..Message::default()
                    }];
                    run.app.open_thread(0);
                }
            }
            assert_eq!(run.composer(), OLD, "thread: {thread}, Esc: {escape}");
        }
    }
}

/// Asking for a file again, over what was written below the last `/upload`, puts that and the
/// draft behind the new one; and a caption that is a command itself is not dropped beside a
/// draft that is aside.
#[test]
fn asking_for_a_file_twice_keeps_every_draft() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.app.perform(Action::Attach);
    run.app.perform(Action::Newline);
    run.app.perform(Action::Newline);
    run.type_text("hello");
    run.app.perform(Action::Attach);
    assert_eq!(run.composer(), "/upload ");
    run.pause();
    let all = format!("{OLD}\n\n/upload \n\nhello");
    assert_eq!(run.held(), all);
    run.key(KeyCode::Esc);
    assert_eq!(run.composer(), all);

    // Whatever has put a text in the place of the command.
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.app.perform(Action::Attach);
    run.app.composer.set_text("hello");
    assert_eq!(
        run.app.draft_text(&run.scope),
        format!("{OLD}\n\nhello"),
        "whatever is in the message box"
    );
    run.app.perform(Action::Attach);
    run.key(KeyCode::Esc);
    assert_eq!(run.composer(), format!("{OLD}\n\nhello"));

    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.app.stash_draft_for_command("/me waves");
    run.app.perform(Action::Attach);
    run.pause();
    let all = format!("{OLD}\n\n/me waves");
    assert_eq!(run.held(), all);
    assert_eq!(run.after_a_restart(), all);
}

/// Another command over an `/upload`: what waits for that waits for the other one, and the
/// `/upload` itself is no draft.
#[test]
fn another_command_over_an_upload_keeps_the_draft_that_waits() {
    let mut run = Run::new(false);
    run.type_text("/upload photo");
    run.answer();
    run.app.stash_draft_for_command("/me ");
    run.type_text("waves");
    assert_eq!(run.app.draft_text(&run.scope), OLD);
    run.key(KeyCode::Esc);
    assert_eq!(run.composer(), OLD);
}

/// A command was deleted, for which a draft is aside. The user opens a thread, by its first
/// message or by a jump into it, and comes back: the draft is in the message box.
#[test]
fn a_draft_aside_for_a_deleted_command_is_back_after_a_look_into_a_thread() {
    for jump in [false, true] {
        for editing in [false, true] {
            let mut run = Run::new(false);
            run.store.held.clear();
            run.answer();
            run.type_text("mine");
            run.app.stash_draft_for_command("/me ");
            run.clear();
            assert_eq!(run.composer(), "");
            if editing {
                run.app.timeline.selected = Some(1);
                run.app.perform(Action::Edit);
                assert!(matches!(run.app.compose_mode, ComposeMode::Edit(_)));
            }
            match jump {
                true => run.app.enter_thread_from_jump("$e0".to_owned()),
                false => run.app.open_thread(0),
            }
            assert!(run.app.thread_open());
            assert_eq!(run.composer(), "");
            run.app.close_thread();
            let said = format!("jump: {jump}, editing: {editing}");
            assert_eq!(run.composer(), "mine", "{said}");
            run.pause();
            assert_eq!(run.held(), "mine", "{said}");
        }
    }
}
