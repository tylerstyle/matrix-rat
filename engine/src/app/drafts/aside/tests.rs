use std::time::Duration;

use super::AsideDraft;
use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::attach::Scope;
use crate::app::drafts::tests::{connected, key, listed, refused, saves, stored, type_text};
use crate::input::KeyCode;
use crate::matrix::{MatrixCmd, MatrixEvent, MatrixHandle};

/// A conversation left while a command was being written there over a saved draft
/// (kept aside meanwhile) keeps that draft: written again after a refusal, and with
/// text that comes back to it from a send that failed. Before, the command was
/// written as its draft, and the text that came back was put above the command.
#[test]
fn what_is_kept_aside_stays_with_a_conversation_that_was_left() {
    let scope: Scope = ("!a".to_owned(), None);
    let (mut app, mut commands) = connected();
    app.on_matrix(stored("!a", ""));
    type_text(&mut app, "hello");
    app.on_event(key(KeyCode::Enter));
    let send = app.drafts.last_send();
    app.composer.set_text("/topic foo");
    app.drafts.aside.insert(
        scope,
        AsideDraft {
            text: "real draft".to_owned(),
            marks: Vec::new(),
        },
    );
    app.perform(Action::OpenRoom(1));
    assert_eq!(app.rooms[0].draft, "/topic foo");
    // The message, stored before it went, stays above it until the send queue holds
    // it.
    assert_eq!(saves(&mut commands), ["!a=hello", "!a=hello\n\nreal draft"]);

    refused(&mut app, "!a");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=hello\n\nreal draft"]);

    app.on_matrix(MatrixEvent::TextNotSent {
        send,
        reason: "Could not send".to_owned(),
    });
    assert_eq!(saves(&mut commands), ["!a=hello\n\nreal draft"]);
    assert_eq!(app.rooms[0].draft, "/topic foo");
    // Back there, the command is given up: the draft is whole again.
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "/topic foo");
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "hello\n\nreal draft");
}

#[test]
fn an_edit_is_not_stored_but_the_draft_behind_it_is() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "draft");
    app.timeline.selected = Some(1);
    app.perform(Action::Edit);
    type_text(&mut app, " changed");
    assert_eq!(app.composer.text(), "line 1 changed");
    app.save_idle_draft(Duration::ZERO);
    assert_eq!(saves(&mut commands), ["!a=draft"]);

    // Sending the edit leaves the draft, in the composer and in the store.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.composer.text(), "draft");
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), Vec::<String>::new());
}

#[test]
fn an_upload_command_is_not_stored_but_the_draft_behind_it_is() {
    let (mut app, mut commands) = connected();
    type_text(&mut app, "caption");
    app.perform(Action::Attach);
    assert_eq!(app.composer.text(), "/upload ");
    type_text(&mut app, "x");
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), ["!a=caption"]);
}

#[test]
fn aside_draft_is_not_lost_when_command_becomes_plain_text_on_leave_quit_or_send() {
    let setup_aside = || {
        let mut app = App::demo();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.rooms.clear();
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.perform(Action::Focus(Pane::Composer));
        type_text(&mut app, "/topic x");
        app.on_matrix(MatrixEvent::Rooms(vec![listed("!a"), listed("!b")]));
        app.on_matrix(stored("!a", "remember milk"));
        assert_eq!(app.composer.text(), "/topic x");
        let _ = saves(&mut commands);
        (app, commands)
    };

    // 1. Leave: deleting `/` turns the command into plain text; switching rooms must
    //    keep both the aside draft and the typed text in the store and on the room.
    let (mut app, mut commands) = setup_aside();
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Delete));
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), ["!a=remember milk\n\ntopic x"]);
    assert_eq!(app.rooms[0].draft, "remember milk\n\ntopic x");
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "remember milk\n\ntopic x");

    // 2. Quit: deleting `/` and quitting saves both instead of overwriting with "topic x".
    let (mut app, mut commands) = setup_aside();
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Delete));
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), ["!a=remember milk\n\ntopic x"]);

    // 3a. Send after deleting `/` via keyboard: the aside draft was already merged
    //     visibly into the composer, so sending sends both (nothing silently lost).
    let (mut app, mut commands) = setup_aside();
    app.on_event(key(KeyCode::Home));
    app.on_event(key(KeyCode::Delete));
    assert_eq!(app.composer.text(), "remember milk\n\ntopic x");
    app.after_a_pause();
    app.on_event(key(KeyCode::Enter));
    let mut sent_plain = None;
    while let Ok(cmd) = commands.try_recv() {
        if let MatrixCmd::Send {
            message: crate::format::Outgoing::Text { plain, .. },
            ..
        } = cmd
        {
            sent_plain = Some(plain);
        }
    }
    assert_eq!(sent_plain.as_deref(), Some("remember milk\n\ntopic x"));

    // 3b. Direct send while aside is still held restores the aside draft into the
    //     composer without clearing the stored draft.
    let (mut app, mut commands) = setup_aside();
    app.composer.set_text("topic x");
    app.perform(Action::Send);
    let mut sent_plain = None;
    let mut cleared = false;
    while let Ok(cmd) = commands.try_recv() {
        match cmd {
            MatrixCmd::Send {
                message: crate::format::Outgoing::Text { plain, .. },
                ..
            } => sent_plain = Some(plain),
            MatrixCmd::SaveDraft { text, .. } if text.is_empty() => cleared = true,
            _ => {}
        }
    }
    assert_eq!(sent_plain.as_deref(), Some("topic x"));
    assert!(!cleared, "sending must not wipe the aside draft");
    assert_eq!(app.composer.text(), "remember milk");
}

#[test]
fn double_slash_escape_stays_aside_until_sent_and_saves_both_on_leave_and_quit() {
    let setup_escaped = || {
        let mut app = App::demo();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.rooms.clear();
        app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
        app.perform(Action::Focus(Pane::Composer));
        type_text(&mut app, "/topic x");
        app.on_matrix(MatrixEvent::Rooms(vec![listed("!a"), listed("!b")]));
        app.on_matrix(stored("!a", "remember milk"));
        assert_eq!(app.composer.text(), "/topic x");
        let _ = saves(&mut commands);
        // Turn `/topic x` into `//topic x` (escaped literal leading `/`).
        app.on_event(key(KeyCode::Home));
        app.on_event(key(KeyCode::Char('/')));
        app.on_event(key(KeyCode::End));
        (app, commands)
    };

    // 1. Send: `//topic x` stays unmerged so `//` is stripped to literal `/topic x`,
    //    and the aside draft returns to the composer afterwards.
    let (mut app, mut commands) = setup_escaped();
    assert_eq!(app.composer.text(), "//topic x");
    app.perform(Action::Send);
    let mut sent_plain = None;
    let mut cleared = false;
    while let Ok(cmd) = commands.try_recv() {
        match cmd {
            MatrixCmd::Send {
                message: crate::format::Outgoing::Text { plain, .. },
                ..
            } => sent_plain = Some(plain),
            MatrixCmd::SaveDraft { text, .. } if text.is_empty() => cleared = true,
            _ => {}
        }
    }
    assert_eq!(sent_plain.as_deref(), Some("/topic x"));
    assert!(!cleared, "sending //escape must not wipe the aside draft");
    assert_eq!(app.composer.text(), "remember milk");

    // 2. Leave: store keeps both texts, while returning still has `//topic x` ready.
    let (mut app, mut commands) = setup_escaped();
    app.perform(Action::OpenRoom(1));
    assert_eq!(saves(&mut commands), ["!a=remember milk\n\n//topic x"]);
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "//topic x");

    // 3. Quit: store keeps both texts.
    let (mut app, mut commands) = setup_escaped();
    app.shut_down_worker();
    assert_eq!(saves(&mut commands), ["!a=remember milk\n\n//topic x"]);

    // 4. Esc on `//topic x` does not wipe the typed message (normal Esc behaviour,
    //    and the saved draft stays aside until the escaped message is sent).
    let (mut app, _commands) = setup_escaped();
    app.esc_closes_chat = false;
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "//topic x");
    app.perform(Action::Send);
    assert_eq!(app.composer.text(), "remember milk");

    let (mut app, mut commands) = setup_escaped();
    app.on_event(key(KeyCode::Esc));
    assert!(app.chat_closed);
    assert_eq!(saves(&mut commands), ["!a=remember milk\n\n//topic x"]);
    app.perform(Action::OpenRoom(0));
    assert_eq!(app.composer.text(), "//topic x");
}

#[test]
fn stash_draft_for_command_preserves_double_slash_and_slash_drafts_across_esc() {
    // 1. `"//literal"` is stashed by `stash_draft_for_command("/goto ")` and restored on Esc.
    let (mut app, _commands) = connected();
    app.composer.set_text("//literal");
    app.stash_draft_for_command("/goto ");
    assert_eq!(app.composer.text(), "/goto ");
    app.perform(Action::Back);
    assert_eq!(app.composer.text(), "//literal");

    // 2. `"/topic long text"` is stashed by `stash_draft_for_command("/goto ")` and restored on Esc.
    let (mut app, _commands) = connected();
    app.composer.set_text("/topic long text");
    app.stash_draft_for_command("/goto ");
    assert_eq!(app.composer.text(), "/goto ");
    app.perform(Action::Back);
    assert_eq!(app.composer.text(), "/topic long text");

    // 3. Replacing one carried `/command` when `aside` already exists keeps `aside` intact.
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.rooms.clear();
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::Focus(Pane::Composer));
    type_text(&mut app, "/topic x");
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!a")]));
    app.on_matrix(stored("!a", "remember milk"));
    app.stash_draft_for_command("/goto ");
    assert_eq!(app.composer.text(), "/goto ");
    app.perform(Action::Back);
    assert_eq!(app.composer.text(), "remember milk");

    // 4. Typing `"//literal"` while `aside` already holds a draft preserves both on stash.
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.rooms.clear();
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::Focus(Pane::Composer));
    type_text(&mut app, "//literal");
    app.on_matrix(MatrixEvent::Rooms(vec![listed("!a")]));
    app.on_matrix(stored("!a", "remember milk"));
    app.stash_draft_for_command("/goto ");
    assert_eq!(app.composer.text(), "/goto ");
    app.perform(Action::Back);
    assert_eq!(app.composer.text(), "remember milk\n\n//literal");
}
