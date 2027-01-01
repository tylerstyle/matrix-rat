//! A message begun in the "New chat" window opens a conversation that has a draft already: it goes alone,
//! and the draft stays.

use std::time::Duration;

use super::{OLD, Run, another_room, begun_for_the_chat};
use crate::action::Action;
use crate::app::drafts::ComposeMode;
use crate::input::KeyCode;
use crate::matrix::below_stored;

/// A message begun in the "New chat" window goes alone with an Enter pressed as the chat
/// opens, also where that has a draft: one that is known, or one that comes from the store a
/// moment later. The draft is above it, stays when the message went, and is in the store all
/// the time.
#[test]
fn a_message_begun_for_a_chat_goes_without_the_draft_the_chat_has() {
    for known in [true, false] {
        let begun = |looked: bool| {
            let mut run = another_room();
            if known {
                run.app.perform(Action::OpenRoom(1));
                run.answer();
                assert_eq!(run.composer(), OLD);
                run.app.perform(Action::OpenRoom(0));
                run.pause();
            }
            begun_for_the_chat(&mut run, "hello ann");
            if !known {
                assert_eq!(run.composer(), "hello ann");
                run.app.save_idle_draft(Duration::ZERO);
                run.work();
                assert_eq!(run.held(), format!("{OLD}\n\nhello ann"));
                run.answer();
            }
            assert_eq!(run.composer(), format!("{OLD}\n\nhello ann"), "{known}");
            if looked {
                run.pause();
                assert_eq!(run.held(), format!("{OLD}\n\nhello ann"));
            }
            run.key(KeyCode::Enter);
            run.work();
            run
        };
        let mut run = begun(false);
        assert_eq!(run.sent, ["hello ann"], "{known}");
        assert_eq!(run.composer(), OLD, "{known}");
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(
            run.sent,
            ["hello ann"],
            "{known}: the key was held too long"
        );
        run.pause();
        assert_eq!(run.held(), OLD);
        assert_eq!(run.after_a_restart(), OLD);

        let run = begun(true);
        assert_eq!(run.sent, [format!("{OLD}\n\nhello ann")], "{known}");
        assert_eq!(run.composer(), "");
        assert_eq!(run.after_a_restart(), "");
    }
}

/// The same where a message is being changed in that chat: what was written before waits
/// behind the change with what was begun, and the user sees both only after it.
#[test]
fn a_message_begun_during_an_edit_goes_without_the_draft_that_waits_there() {
    let edited = |written: &str| {
        let mut run = Run::new(false);
        run.answer();
        run.pause();
        run.clear();
        run.type_text(written);
        run.app.timeline.selected = Some(1);
        run.app.perform(Action::Edit);
        begun_for_the_chat(&mut run, "hello ann");
        run.app.after_a_pause();
        assert_eq!(run.composer(), "line 1");
        assert_eq!(run.app.compose_mode, ComposeMode::Edit(1));
        run.type_text("!");
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, ["line 1!"]);
        assert_eq!(run.composer(), below_stored(written, "hello ann"));
        run
    };
    let mut run = edited("mine");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["line 1!", "hello ann"]);
    assert_eq!(run.composer(), "mine");
    assert_eq!(run.after_a_restart(), "mine");

    let mut run = edited("mine");
    run.pause();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["line 1!", "mine\n\nhello ann"]);
    assert_eq!(run.after_a_restart(), "");

    // Nothing waited there.
    let mut run = edited("");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["line 1!", "hello ann"]);
    assert_eq!(run.after_a_restart(), "");
}

/// The chat is open and an answer to one of its messages is half written: that stays an
/// answer. What was begun does not go alone in its place; both go once they were seen.
#[test]
fn a_message_begun_during_a_reply_does_not_become_the_reply() {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.clear();
    run.app.timeline.selected = Some(0);
    run.app.perform(Action::Reply);
    assert_eq!(run.app.compose_mode, ComposeMode::Reply(0));
    run.type_text("I think");
    begun_for_the_chat(&mut run, "hello ann");
    let both = "I think\n\nhello ann";
    assert_eq!(run.composer(), both);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, Vec::<String>::new());
    assert_eq!(run.composer(), both);
    assert_eq!(run.app.compose_mode, ComposeMode::Reply(0));
    assert_eq!(run.toast(), Some("Press Enter again to send the reply"));
    run.pause();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, [both]);
    assert_eq!(run.composer(), "");
}

/// A command that waits in the chat is a draft as any other: it is not run by an Enter for
/// what was begun, takes nothing of it, and is there again after it.
#[test]
fn a_message_begun_for_a_chat_goes_without_the_command_that_waits_there() {
    for command in ["/poll Lunch?", "/upload photo", "/me waves"] {
        let mut run = another_room();
        run.app.perform(Action::OpenRoom(1));
        run.answer();
        run.pause();
        run.clear();
        run.type_text(command);
        run.app.perform(Action::OpenRoom(0));
        run.pause();
        begun_for_the_chat(&mut run, "hello ann");
        assert_eq!(run.composer(), format!("{command}\n\nhello ann"));
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, ["hello ann"], "{command}");
        assert!(run.app.modal.is_none(), "{command}: {:?}", run.app.modal);
        assert_eq!(run.composer(), command);
    }
}

/// An answer to a message is half written, a message begun for this chat is below it, and the
/// text of the drafts file comes above both: the answer is one still, and does not go out as
/// a message, nor does what was begun go in its place.
#[test]
fn a_half_written_reply_stays_one_below_the_text_of_the_drafts_file() {
    let mut run = Run::new(false);
    run.store.held.clear();
    run.answer();
    run.app.timeline.selected = Some(0);
    run.app.perform(Action::Reply);
    run.type_text("I think");
    begun_for_the_chat(&mut run, "hello ann");
    run.worker_is_back_with_file(&[("from the file", false)]);
    let all = "from the file\n\nI think\n\nhello ann";
    assert_eq!(run.composer(), all);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, Vec::<String>::new());
    assert_eq!(run.composer(), all);
    assert_eq!(run.toast(), Some("Press Enter again to send the reply"));
}

/// The chat opens with what was begun while a command is written there, for which a draft is
/// aside: all of it is there, the message goes alone, and the rest stays.
#[test]
fn a_message_begun_over_a_command_keeps_the_draft_that_is_aside_for_it() {
    for edited in [false, true] {
        for command in ["/poll ", "/upload "] {
            let mut run = Run::new(false);
            run.store.held.clear();
            run.answer();
            run.type_text("mine");
            run.app.stash_draft_for_command(command);
            run.type_text("x");
            if edited {
                run.app.timeline.selected = Some(1);
                run.app.perform(Action::Edit);
            }
            begun_for_the_chat(&mut run, "hello ann");
            if edited {
                run.app.after_a_pause();
                run.type_text("!");
                run.key(KeyCode::Enter);
                run.work();
                assert_eq!(run.sent, ["line 1!"]);
                run.sent.clear();
            }
            let rest = format!("mine\n\n{command}x");
            let said = format!("{command}, edited: {edited}");
            assert_eq!(run.composer(), format!("{rest}\n\nhello ann"), "{said}");
            run.key(KeyCode::Enter);
            run.work();
            assert_eq!(run.sent, ["hello ann"], "{said}");
            assert_eq!(run.composer(), rest, "{said}");
            run.pause();
            assert_eq!(run.held(), rest, "{said}");
        }
    }
}

/// What is begun starts with the same words as the draft the chat has just got: the draft is
/// still that alone, and the whole message goes.
#[test]
fn a_message_begun_with_the_words_of_the_draft_goes_whole() {
    let mut run = another_room();
    run.store.held.insert(run.scope.clone(), "Hi".to_owned());
    run.app.perform(Action::OpenRoom(1));
    run.answer();
    assert_eq!(run.composer(), "Hi");
    begun_for_the_chat(&mut run, "Hi ann");
    assert_eq!(run.composer(), "Hi\n\nHi ann");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["Hi ann"]);
    assert_eq!(run.composer(), "Hi");
}

/// The stored draft stands above a command that was written on after it went aside for a
/// message. Were it taken away for the text of the drafts file, that command would be all
/// there is, and no draft.
#[test]
fn a_text_with_a_command_in_it_stays_whole_as_the_drafts_file_comes() {
    let mut run = Run::new(false);
    run.answer();
    run.app.after_a_pause();
    run.app.stash_draft_for_command("/poll ");
    run.type_text("Lunch?");
    begun_for_the_chat(&mut run, "hello ann");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["hello ann"]);
    run.type_text(" Today");
    let written = format!("{OLD}\n\n/poll Lunch? Today");
    assert_eq!(run.composer(), written);
    run.worker_is_back_with_file(&[("from the file", false)]);
    let all = format!("from the file\n\n{written}");
    assert_eq!(run.composer(), all);
    run.work();
    assert_eq!(run.after_a_restart(), all);
}
