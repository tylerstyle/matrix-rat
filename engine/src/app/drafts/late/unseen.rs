//! A draft that came by itself and that the user has not looked at yet: nothing sends it, whatever key is
//! pressed in that moment.

use super::{KEPT, OLD, Run, begun_for_the_chat};
use crate::action::{Action, Pane};
use crate::complete::MentionMark;
use crate::format::Outgoing;
use crate::input::KeyCode;
use crate::matrix::{MatrixCmd, MatrixEvent, below_stored};

/// Enter in the moment in which the stored draft comes sends what the user wrote, and
/// nothing else: the draft is in the composer after it.
#[test]
fn a_stored_draft_is_not_sent_by_an_enter_that_was_pressed_as_it_came() {
    // Typed without a stop, with letters after the answer as well.
    let mut run = Run::new(false);
    run.type_text("see you la");
    run.answer();
    run.type_text("ter");
    assert_eq!(run.composer(), format!("{OLD}\n\nsee you later"));
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["see you later"]);
    assert_eq!(run.composer(), OLD);
    // The key is held a moment too long.
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["see you later"]);
    // Seen, it goes as any draft does.
    run.pause();
    assert_eq!(run.held(), OLD);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["see you later", OLD]);
    assert_eq!(run.composer(), "");
    assert_eq!(run.held(), "");

    // The last key was a while ago as the answer came: Enter was on its way.
    let mut run = Run::new(false);
    run.type_text("yes");
    run.pause();
    run.answer();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["yes"]);
    assert_eq!(run.composer(), OLD);

    // Into a composer in which nothing was written yet.
    let mut run = Run::new(false);
    run.answer();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, Vec::<String>::new());
    assert_eq!(run.composer(), OLD);
    // Typed in that moment, it is the message all the same.
    run.type_text("hi");
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["hi"]);
    assert_eq!(run.composer(), OLD);

    // Both were looked at: both go.
    let mut run = Run::new(false);
    run.type_text("and this");
    run.answer();
    run.pause();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, [format!("{OLD}\n\nand this")]);
    assert_eq!(run.composer(), "");
    assert_eq!(run.held(), "");
}

/// So does an Enter pressed as a command ends: what was kept aside for it has just come.
#[test]
fn a_stored_draft_that_comes_back_after_a_command_is_not_sent_by_the_same_enter() {
    let mut run = Run::new(false);
    run.type_text("/poll Lunch");
    run.answer();
    assert_eq!(run.composer(), "/poll Lunch");
    run.pause();
    run.type_text("?");
    run.key(KeyCode::Enter);
    run.app.modal = None;
    assert_eq!(run.composer(), OLD);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, Vec::<String>::new());
    assert_eq!(run.composer(), OLD);
}

/// With files attached Enter asks to look at the caption first, as where it changes while
/// they are read: also where nothing was written. After a look the files go with it.
#[test]
fn a_stored_draft_does_not_become_the_caption_of_files_unseen() {
    for written in ["", "mine"] {
        let mut run = Run::new(false);
        run.app.attach_files(vec![crate::upload::Chosen {
            name: "notes.txt".to_owned(),
            size: 5,
            source: crate::upload::Source::Bytes {
                name: "notes.txt".to_owned(),
                mime: String::new(),
                data: b"notes"[..].into(),
                video: None,
                small: None,
            },
        }]);
        run.type_text(written);
        run.answer();
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.app.attachments().len(), 1);
        assert_eq!(run.captions, Vec::<String>::new());
        assert_eq!(run.toast(), Some("Press Enter again to send the files"));
        let caption = below_stored(OLD, written);
        assert_eq!(run.composer(), caption);
        run.pause();
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.captions, [caption]);
        assert!(run.app.attachments().is_empty());
        assert_eq!(run.composer(), "");
    }
}

/// A draft with a mention in it that came into the composer by itself, with `written` below
/// it: `@bob` is Bob in the draft, and only a word in what was written.
fn a_mention_came_above(written: &str) -> Run {
    let mut run = Run::new(false);
    run.answer();
    run.pause();
    run.key(KeyCode::Left);
    run.clear();
    run.type_text(written);
    run.app.complete.marks = vec![MentionMark::user("@bob", "@bob:x")];
    run.app.save_room_marks("!a:x");
    run.app
        .merge_saved_draft(&run.scope.clone(), "ask @bob", true);
    assert_eq!(run.composer(), below_stored("ask @bob", written));
    run
}

pub(super) fn mentions(run: &Run) -> Vec<String> {
    match run.app.format_outgoing(run.composer()) {
        Outgoing::Text { mentions, .. } => mentions
            .map(|mentions| mentions.user_ids.iter().map(ToString::to_string).collect())
            .unwrap_or_default(),
        _ => panic!("a text"),
    }
}

/// Who is mentioned in the draft is not mentioned in what goes without it, though it has
/// the same word, and still is in the draft once that is back.
#[test]
fn a_mention_in_a_draft_that_came_by_itself_stays_with_it() {
    let mut run = a_mention_came_above("not @bob");
    run.key(KeyCode::Enter);
    let mentioned = run.work();
    assert_eq!(run.sent, ["not @bob"]);
    assert_eq!(mentioned, Vec::<String>::new());
    assert_eq!(run.composer(), "ask @bob");
    assert_eq!(mentions(&run), ["@bob:x"]);

    // One in what was written goes with that.
    let mut run = a_mention_came_above("and @ann");
    let at = run.composer().find("@ann");
    let ann = MentionMark::user("@ann", "@ann:x").with_at(at);
    run.app.complete.marks.push(ann);
    run.key(KeyCode::Enter);
    assert_eq!(run.work(), ["@ann:x"]);
    assert_eq!(run.composer(), "ask @bob");
    assert_eq!(mentions(&run), ["@bob:x"]);

    // Written on right behind a draft that came into an empty composer.
    let mut run = a_mention_came_above("");
    assert_eq!(run.composer(), "ask @bob");
    run.type_text(" not @bob");
    run.key(KeyCode::Enter);
    assert_eq!(run.work(), Vec::<String>::new());
    assert_eq!(run.sent.len(), 1);
    assert_eq!(run.composer(), "ask @bob");
    assert_eq!(mentions(&run), ["@bob:x"]);

    // Ctrl-C takes what was written, and leaves the draft as it is.
    let mut run = a_mention_came_above("not @bob");
    run.clear();
    assert_eq!(run.composer(), "ask @bob");
    assert_eq!(mentions(&run), ["@bob:x"]);
}

/// A draft comes from the store behind a command, or for a conversation that was left with
/// one: opened again, that shows the command, and an Enter pressed as the draft comes back
/// does not send it.
#[test]
fn a_draft_behind_a_command_is_not_seen_by_opening_its_conversation() {
    for left_first in [false, true] {
        let mut run = Run::new(false);
        run.type_text("/poll Lunch?");
        if !left_first {
            run.answer();
        }
        run.app.perform(Action::OpenRoom(1));
        run.pause();
        if left_first {
            run.answer();
        }
        run.app.perform(Action::OpenRoom(0));
        run.app.perform(Action::Focus(Pane::Composer));
        run.app.after_a_pause();
        assert_eq!(run.composer(), "/poll Lunch?");
        run.key(KeyCode::Enter);
        run.app.modal = None;
        assert_eq!(run.composer(), OLD, "left first: {left_first}");
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, Vec::<String>::new(), "left first: {left_first}");
        run.pause();
        run.key(KeyCode::Enter);
        run.work();
        assert_eq!(run.sent, [OLD], "left first: {left_first}");
    }
}

/// A message could not be sent, and comes back above a stored draft that has just come: that
/// was not seen yet, and an Enter pressed as it comes sends neither.
#[test]
fn a_message_that_comes_back_above_an_unseen_draft_is_not_sent_with_it() {
    let mut run = Run::new(false);
    run.type_text("hello");
    run.key(KeyCode::Enter);
    let mut sent = None;
    while let Ok(command) = run.commands.try_recv() {
        if let MatrixCmd::Send { send, .. } = command {
            sent = Some(send);
        }
    }
    let send = sent.expect("it is on its way");
    run.answer();
    assert_eq!(run.composer(), OLD);
    run.app.on_matrix(MatrixEvent::TextNotSent {
        send,
        reason: "no".to_owned(),
    });
    let both = format!("hello\n\n{OLD}");
    assert_eq!(run.composer(), both);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, Vec::<String>::new());
    assert_eq!(run.composer(), both);
    run.pause();
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, [both]);
}

/// A message went without the command that waits in its chat, and the stored draft comes in
/// that moment. It waits for the command, and is not taken for seen as that is run.
#[test]
fn a_stored_draft_that_waits_for_a_command_nobody_looked_at_is_not_seen_either() {
    let mut run = Run::new(false);
    run.type_text("/poll Lunch?");
    begun_for_the_chat(&mut run, "hello ann");
    run.key(KeyCode::Enter);
    assert_eq!(run.composer(), "/poll Lunch?");
    run.answer();
    run.app.after_a_pause();
    run.type_text("!");
    run.key(KeyCode::Enter);
    run.app.modal = None;
    assert_eq!(run.composer(), OLD);
    run.clear();
    assert_eq!(run.composer(), OLD);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, ["hello ann"]);
}

/// The stored draft has just come, and is taken away at once: what is written then is the
/// user's, also where it begins with the same letters.
#[test]
fn a_text_that_begins_like_a_draft_just_deleted_goes_whole() {
    let mut run = Run::new(false);
    run.answer();
    run.take_back(OLD.len());
    assert_eq!(run.composer(), "");
    run.type_text(KEPT);
    run.key(KeyCode::Enter);
    run.work();
    assert_eq!(run.sent, [KEPT]);
    assert_eq!(run.composer(), "");
}

/// A stored draft has just come and waits for a command, unseen, as its conversation is left.
/// Then the connection stops, and the last message there, which nobody has confirmed, comes
/// back above it: neither is given up with the command. Whatever the user does in between.
#[test]
fn a_message_that_comes_back_above_an_unseen_draft_leaves_it_unseen() {
    for command in ["/upload ", "/me "] {
        for at_once in [true, false] {
            let mut run = Run::new(false);
            run.type_text("hi");
            run.key(KeyCode::Enter);
            let text = run.store.first(&run.scope);
            run.app.on_matrix(MatrixEvent::Draft {
                room_id: "!a:x".to_owned(),
                thread: None,
                text,
            });
            assert_eq!(run.composer(), OLD);
            match command {
                "/upload " => run.app.perform(Action::Attach),
                _ => run.app.stash_draft_for_command(command),
            }
            run.app.perform(Action::OpenRoom(1));
            if !at_once {
                run.type_text("elsewhere");
            }
            run.crash();
            run.app.perform(Action::OpenRoom(0));
            assert_eq!(run.composer(), command);
            run.clear();
            let both = format!("hi\n\n{OLD}");
            let left = run.app.draft_text(&run.scope);
            assert_eq!(left, both, "{command}, at once: {at_once}");
            if command != "/upload " {
                // (Ctrl-C takes only the command away: what is aside for it waits for Esc.)
                assert_eq!(run.composer(), "");
                run.key(KeyCode::Esc);
            }
            assert_eq!(run.composer(), both, "{command}, at once: {at_once}");
        }
    }

    // A message alone is the user's own, and goes with the command.
    let mut run = Run::new(false);
    run.store.held.clear();
    run.answer();
    run.type_text("hi");
    run.key(KeyCode::Enter);
    run.app.perform(Action::Attach);
    run.app.perform(Action::OpenRoom(1));
    run.crash();
    run.app.perform(Action::OpenRoom(0));
    assert_eq!(run.app.draft_text(&run.scope), "hi");
    run.clear();
    assert_eq!(run.composer(), "");
}

/// The text of the drafts file comes right after the conversation was left, where a stored
/// draft waits unseen for a command.
#[test]
fn the_drafts_file_above_an_unseen_draft_leaves_it_unseen() {
    let mut run = Run::new(false);
    run.answer();
    run.app.perform(Action::Attach);
    run.app.perform(Action::OpenRoom(1));
    run.read_file("of the file", true);
    run.app.perform(Action::OpenRoom(0));
    assert_eq!(run.composer(), "/upload ");
    run.clear();
    assert_eq!(run.composer(), format!("of the file\n\n{OLD}"));
}

/// The same text comes twice for a conversation where a command is being written: from the
/// drafts file and from the store, which had refused that of the file, or as a message that
/// comes back. It is there once, and as little seen as before.
#[test]
fn a_draft_that_comes_twice_behind_a_command_is_still_unseen() {
    for command in ["/upload ", "/me "] {
        for (left_first, message) in [(false, ""), (false, OLD), (true, OLD), (true, "the old ")] {
            let mut run = Run::new(false);
            let text = if message.is_empty() { OLD } else { message };
            let text = text.trim();
            if !message.is_empty() {
                run.store.held.clear();
                run.type_text(message);
                run.key(KeyCode::Enter);
            }
            match command {
                "/upload " => run.app.perform(Action::Attach),
                _ => run.app.stash_draft_for_command(command),
            }
            assert_eq!(run.composer(), command);
            if message.is_empty() {
                run.store.full = true;
                run.read_file(text, true);
                run.work();
                run.store.full = false;
                run.answer();
            } else {
                run.read_file(text, true);
                if left_first {
                    run.app.perform(Action::OpenRoom(1));
                }
                run.crash();
                run.app.perform(Action::OpenRoom(0));
            }
            assert_eq!(run.composer(), command);
            let said = format!("{command}, left first: {left_first}, {message:?}");
            assert_eq!(run.app.draft_text(&run.scope).trim(), text, "{said}");
            if command == "/upload " {
                run.clear();
                assert_eq!(run.composer().trim(), text, "{said}");
                continue;
            }
            // The command becomes a message, which goes without what comes back above it.
            run.take_back(command.len());
            run.type_text("hi");
            assert_eq!(run.composer(), format!("{text}\n\nhi"), "{said}");
            if message.is_empty() {
                run.key(KeyCode::Enter);
                run.work();
                assert_eq!(run.sent, ["hi"], "{said}");
                assert_eq!(run.composer(), text, "{said}");
            }
        }
    }
}
