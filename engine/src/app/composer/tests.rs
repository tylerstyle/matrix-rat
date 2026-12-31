use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::ComposeMode;
use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::tests::{
    connected, drain, drawn, find, key, key_mod, redraw, remote, timeline, type_text, with_messages,
};
use crate::format::Outgoing;
use crate::input::{InputEvent, KeyCode, KeyModifiers};
use crate::keymap::{self, Context, Keymap};
use crate::matrix::{MatrixCmd, MatrixHandle};
use crate::modal::Modal;
use crate::model::{ItemRef, Message, MsgKind, SendState};

#[test]
fn typing_and_sending() {
    let (mut app, _) = drawn();
    let before = app.rooms[0].messages.len();
    type_text(&mut app, "hello");
    app.on_event(key_mod(KeyCode::Enter, KeyModifiers::SHIFT));
    type_text(&mut app, "world");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[0].messages.len(), before + 1);
    assert_eq!(app.rooms[0].messages.last().unwrap().body, "hello\nworld");
    assert!(app.composer.is_empty());
    // Whitespace only is not sent.
    type_text(&mut app, "   ");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[0].messages.len(), before + 1);
}

#[test]
fn edit_last_edits_the_own_latest_message() {
    let mut app = with_messages(&[
        (false, "hello"),
        (true, "first"),
        (true, "second"),
        (true, "a file"),
        (true, "gone"),
        (false, "bye"),
    ]);
    // Not everything of ours can be edited: the newest that can is taken.
    app.rooms[0].messages[3].file = Some(crate::model::Attachment {
        key: "k".into(),
        name: "a.pdf".into(),
        size: None,
        kind: crate::model::MediaKind::File,
        source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
            "mxc://example.org/a".into(),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    });
    app.rooms[0].messages[4].kind = MsgKind::Redacted;
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Edit(2));
    assert_eq!(app.composer.text(), "second");
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.timeline.selected, None);

    // It is an edit like any other: Enter changes the message, nothing is added.
    type_text(&mut app, "!");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[0].messages.len(), 6);
    let edited = &app.rooms[0].messages[2];
    assert_eq!((edited.body.as_str(), edited.edited), ("second!", true));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(app.composer.is_empty());

    // Esc gives it up and leaves the composer empty again.
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Edit(2));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(app.composer.is_empty());

    // While editing, Up goes to the messages and leaves the edit as it is.
    app.perform(Action::EditLast);
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.compose_mode, ComposeMode::Edit(2));
    assert_eq!(app.focus, Pane::Timeline);
}

#[test]
fn edit_last_edits_an_action_as_an_action() {
    let mut app = with_messages(&[(true, "waves")]);
    app.rooms[0].messages[0].kind = MsgKind::Emote;
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    assert_eq!(app.composer.text(), "/me waves");
}

#[test]
fn send_notice_action_command_and_edit_round_trip() {
    let (mut app, _terminal) = drawn();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    // Existing draft is stashed while composing `/notice `.
    type_text(&mut app, "keep draft");
    app.perform(Action::SendNotice);
    assert_eq!(app.composer.text(), "/notice ");
    type_text(&mut app, "**deploy** ok");
    app.on_event(key(KeyCode::Enter));
    let sent_notice = std::iter::from_fn(|| commands.try_recv().ok()).find_map(|cmd| match cmd {
        MatrixCmd::Send {
            message: Outgoing::Notice { plain, html, .. },
            ..
        } => Some((plain, html)),
        _ => None,
    });
    assert_eq!(
        sent_notice,
        Some((
            "**deploy** ok".to_owned(),
            Some("<strong>deploy</strong> ok".to_owned())
        ))
    );
    assert_eq!(app.composer.text(), "keep draft");

    // Palette lists SendNotice even unbound, and `/not` completes `/notice`.
    let pal = crate::palette::Palette::open(app.palette_context());
    let notice_entry = pal
        .entries
        .iter()
        .find(|e| e.target == crate::palette::Target::Action(Action::SendNotice))
        .expect("SendNotice in palette");
    assert!(notice_entry.enabled);
    assert_eq!(notice_entry.title, "Send a notice");
    assert!(
        crate::complete::COMMANDS
            .iter()
            .any(|(cmd, _)| *cmd == "/notice")
    );

    // Demo mode: `/notice` appends a `MsgKind::Notice` message, and editing it keeps `/notice `.
    let mut demo = App::demo();
    demo.composer.set_text("/notice heads up");
    demo.on_event(key(KeyCode::Enter));
    let last = demo.rooms[0].messages.last().unwrap();
    assert_eq!(last.kind, MsgKind::Notice);
    assert_eq!(last.body, "heads up");
    let idx = demo.rooms[0].messages.len() - 1;
    demo.edit_message(idx);
    assert_eq!(demo.composer.text(), "/notice heads up");
}

#[test]
fn edit_last_leaves_a_message_that_was_not_sent_to_the_messages_pane() {
    let mut app = with_messages(&[(true, "sent"), (true, "not sent")]);
    app.rooms[0].messages[1].state = SendState::Failed;
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(1));

    // One that is still on its way can be corrected.
    app.rooms[0].messages[1].state = SendState::Sending;
    app.perform(Action::Focus(Pane::Composer));
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Edit(1));

    // So does one with an edit that could not be sent.
    let mut app = with_messages(&[(true, "sent"), (true, "edit not sent")]);
    app.rooms[0].messages[1].edit_error = Some("not allowed in this room".into());
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(1));
}

/// It waits like one that was not tried yet, and nobody has to decide about it.
#[test]
fn edit_last_edits_a_message_that_is_tried_again_by_itself() {
    let failed: [fn(&mut Message); 2] = [
        |message| {
            message.state = SendState::Failed;
            message.tried_again.message = true;
        },
        |message| {
            message.edit_error = Some("trying again".into());
            message.tried_again.changes.edit = true;
        },
    ];
    for fails in failed {
        let mut app = with_messages(&[(true, "sent"), (true, "tried again")]);
        fails(&mut app.rooms[0].messages[1]);
        app.perform(Action::EditLast);
        assert_eq!(app.compose_mode, ComposeMode::Edit(1));
        assert_eq!(app.composer.text(), "tried again");
    }
}

/// However far a message is: whoever may edit it with the key finds it in the menu and in the palette, too.
#[test]
fn the_menu_and_the_palette_offer_edit_exactly_where_the_key_does_it() {
    type Change = fn(&mut Message);
    let poll = || crate::model::PollInfo {
        editable: true,
        ..Default::default()
    };
    let file = || crate::gallery::testing::attachment("a.txt", crate::model::MediaKind::File);
    let changes: [(&str, bool, Change); 12] = [
        ("sent", true, |_| {}),
        ("an action", true, |it| it.kind = MsgKind::Emote),
        ("waits", true, |it| {
            (it.state, it.held) = (SendState::Sending, true);
        }),
        ("tried again", true, |it| {
            it.state = SendState::Failed;
            it.tried_again.message = true;
        }),
        ("refused", true, |it| it.state = SendState::Failed),
        ("its edit was refused", true, |it| {
            it.edit_error = Some("no".into());
        }),
        ("a poll", true, |it| it.poll = Some(Default::default())),
        ("a poll that has ended", false, |it| {
            it.poll = Some(crate::model::PollInfo {
                ended: true,
                ..Default::default()
            });
        }),
        ("a file that was lost", false, |it| {
            (it.state, it.send_lost) = (SendState::Failed, true);
        }),
        ("deleted", false, |it| it.kind = MsgKind::Redacted),
        ("a deleted poll", false, |it| {
            it.kind = MsgKind::Redacted;
            it.poll = Some(Default::default());
        }),
        ("of somebody else", false, |it| it.own = false),
    ];
    for (which, can_be, change) in changes {
        let mut app = with_messages(&[(true, "mine")]);
        let message = &mut app.rooms[0].messages[0];
        change(message);
        if let Some(it) = message.poll.as_mut().filter(|it| !it.ended) {
            *it = poll();
        }
        if message.send_lost {
            message.file = Some(file());
        }
        let number = ItemRef::Transaction("1".into());
        let event = ItemRef::Event("$1:example.org".into());
        let is_sent = message.state == SendState::Sent;
        message.item = Some(if is_sent { event } else { number });
        for connected in [true, false] {
            let facts = crate::menu::MessageFacts {
                connected,
                ..Default::default()
            };
            let items = crate::menu::message_items(&app.messages()[0], facts, &app.keymap);
            let offers = items.iter().any(|item| item.label == "Edit");
            assert_eq!(offers, can_be, "the menu: {which}");
        }
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(0);
        assert_eq!(app.palette_context().selection.can_edit, can_be, "{which}");
        app.perform(Action::Edit);
        let edits = app.compose_mode == ComposeMode::Edit(0)
            || matches!(app.modal, Some(Modal::PollForm(_)));
        assert_eq!(edits, can_be, "the key: {which}");
    }
}

#[test]
fn edit_last_follows_its_key() {
    let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
    app.keymap.apply_rebind(
        Context::Composer,
        Action::EditLast,
        KeyCode::F(8),
        KeyModifiers::NONE,
    );
    app.on_event(key(KeyCode::F(8)));
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    assert_eq!(app.composer.text(), "mine");
}

#[test]
fn edit_last_is_in_the_palette_once_with_or_without_a_key() {
    let listed = |app: &mut App| {
        app.perform(Action::OpenPalette);
        let count = match &app.modal {
            Some(Modal::Palette(palette)) => (0..)
                .map_while(|at| palette.entry_at(at))
                .filter(|entry| entry.title == "Edit your last message")
                .count(),
            _ => panic!("no palette"),
        };
        app.modal = None;
        count
    };
    let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
    assert_eq!(listed(&mut app), 1);
    app.keymap.apply_rebind(
        Context::Composer,
        Action::EditLast,
        KeyCode::F(8),
        KeyModifiers::NONE,
    );
    assert_eq!(listed(&mut app), 1);
}

#[test]
fn edit_last_says_why_when_there_is_nothing_to_edit() {
    let toast = |app: &App| app.toast.as_ref().map(|(text, _)| text.clone());
    // Nothing of ours in the room.
    let mut app = with_messages(&[(false, "theirs")]);
    app.perform(Action::EditLast);
    assert_eq!(
        toast(&app).as_deref(),
        Some("There is no message of yours to edit here")
    );
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.timeline.selected, None);
    // Something is being written.
    let mut app = with_messages(&[(true, "mine")]);
    for c in "draft".chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
    app.perform(Action::EditLast);
    assert_eq!(
        toast(&app).as_deref(),
        Some("Finish what you are writing first")
    );
    assert_eq!(app.composer.text(), "draft");
    assert_eq!(app.compose_mode, ComposeMode::Normal);
}

#[test]
fn edit_last_works_in_the_vim_preset_too() {
    let mut app = with_messages(&[(true, "mine"), (false, "theirs")]);
    app.keymap = Keymap::from_preset(keymap::Preset::Vim);
    app.perform(Action::EditLast);
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    // Esc is "to the messages" there and leaves the edit as it is, like one begun
    // with `e`; Ctrl-C gives it up.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    app.on_event(key(KeyCode::Char('i')));
    assert_eq!(app.focus, Pane::Composer);
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(app.composer.is_empty());
}

#[test]
fn ctrl_c_gives_up_an_edit_or_a_reply_even_with_nothing_typed() {
    // An edit whose text was erased by hand.
    let mut app = with_messages(&[(true, "ab"), (false, "theirs")]);
    app.perform(Action::EditLast);
    app.on_event(key(KeyCode::Backspace));
    app.on_event(key(KeyCode::Backspace));
    assert!(app.composer.is_empty());
    assert_eq!(app.compose_mode, ComposeMode::Edit(0));
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(!app.should_quit);
    assert_eq!(app.rooms[0].messages[0].body, "ab");

    // The draft that waited behind the edit is back, not cleared with it.
    let mut app = with_messages(&[(true, "ab")]);
    type_text(&mut app, "draft");
    app.timeline.selected = Some(0);
    app.perform(Action::Edit);
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.composer.text(), "draft");

    // A reply that was begun and not written.
    let mut app = with_messages(&[(false, "theirs")]);
    app.timeline.selected = Some(0);
    app.perform(Action::Reply);
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    // With nothing to give up it still only says how to quit.
    app.on_event(key_mod(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.toast.is_some());
    assert!(!app.should_quit);
}

#[test]
fn the_edit_banner_names_the_key_that_cancels() {
    let mut app = with_messages(&[(true, "mine")]);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    app.perform(Action::EditLast);
    redraw(&mut app, &mut terminal);
    find(&terminal, "✎ Editing your message · Esc cancel");

    // In the vim preset Esc goes to the messages; Ctrl-C is what cancels.
    app.keymap = Keymap::from_preset(keymap::Preset::Vim);
    redraw(&mut app, &mut terminal);
    find(&terminal, "✎ Editing your message · Ctrl-C cancel");

    // A key of its own for it is named first.
    app.keymap.apply_rebind(
        Context::Composer,
        Action::CancelCompose,
        KeyCode::F(9),
        KeyModifiers::NONE,
    );
    redraw(&mut app, &mut terminal);
    find(&terminal, "✎ Editing your message · F9 cancel");
    app.on_event(key(KeyCode::F(9)));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
}

#[test]
fn typing_notices_and_retry() {
    let (mut app, mut terminal, mut commands) = connected();
    drain(&mut commands);
    type_text(&mut app, "he");
    // One notice for a burst of typing, not one per key.
    assert_eq!(drain(&mut commands), ["Typing(!a, true)"]);
    // Commands are not announced as typing.
    app.composer.take();
    app.on_event(key(KeyCode::Char('/')));
    assert_eq!(drain(&mut commands), ["Typing(!a, false)"]);
    app.composer.take();
    type_text(&mut app, "hello");
    drain(&mut commands);
    // Switching rooms stops the notice in the room we leave.
    app.open_room(1);
    assert!(drain(&mut commands).contains(&"Typing(!a, false)".to_owned()));
    // Sending stops it too.
    type_text(&mut app, "x");
    app.on_event(key(KeyCode::Enter));
    let seen = drain(&mut commands);
    // Stored before it goes, and it stays the stored draft until the send queue
    // holds the message.
    assert_eq!(
        seen[seen.len() - 3..],
        ["SaveDraft(!b, 1 bytes)", "Send(!b)", "Typing(!b, false)"],
        "{seen:?}"
    );
    assert_eq!(
        seen.iter()
            .filter(|seen| seen.starts_with("SaveDraft"))
            .count(),
        1
    );

    // A failed message offers retry on Enter and discard on Delete.
    let mut failed = remote("9", "me", "did not go");
    failed.state = SendState::Failed;
    failed.item = Some(ItemRef::Transaction("txn1".into()));
    app.on_matrix(timeline(&app, vec![failed]));
    drain(&mut commands);
    app.on_event(key(KeyCode::Up));
    redraw(&mut app, &mut terminal);
    find(&terminal, "try again");
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Delete));
    // Discarded, its text comes back into the composer.
    assert_eq!(drain(&mut commands)[..2], ["Retry(!b)", "Redact(!b)"]);
    assert_eq!(app.composer.text(), "did not go");
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    app.composer.take();
    app.on_event(key(KeyCode::Esc));
    drain(&mut commands);

    // Switched off in the config: no notices at all.
    app.typing_notices = false;
    type_text(&mut app, "quiet");
    assert!(drain(&mut commands).is_empty());
}

/// Others see "typing" only for what the user types: not when a discarded message
/// comes back, not for a waiting draft while the user scrolls, not for the draft
/// another room brings along. The next key typed is typing again.
#[test]
fn only_what_is_typed_tells_the_room_we_are_typing() {
    let (mut app, mut terminal, mut commands) = connected();
    let typing = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        drain(commands)
            .into_iter()
            .filter(|seen| seen.starts_with("Typing"))
            .collect::<Vec<_>>()
    };
    let mut failed = remote("9", "me", "did not go");
    failed.state = SendState::Failed;
    failed.item = Some(ItemRef::Transaction("txn1".into()));
    app.on_matrix(timeline(&app, vec![failed]));
    drain(&mut commands);
    app.on_event(key(KeyCode::Up));
    redraw(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Delete));
    assert_eq!(app.composer.text(), "did not go");
    assert_eq!(typing(&mut commands), Vec::<String>::new());

    // Long after, a scroll while the draft waits.
    app.typing_sent = None;
    app.on_event(InputEvent::Scroll {
        column: 0,
        row: 0,
        lines: -1,
    });
    assert_eq!(typing(&mut commands), Vec::<String>::new());

    // Typed on: typing.
    app.perform(Action::Focus(Pane::Composer));
    app.on_event(key(KeyCode::Char('!')));
    assert_eq!(typing(&mut commands), ["Typing(!a, true)"]);

    // The next room has a draft of its own: it comes along, and is no typing there.
    app.rooms[1].draft = "waiting in beta".to_owned();
    app.on_event(key_mod(KeyCode::Down, KeyModifiers::CONTROL));
    assert_eq!(app.room_id().as_deref(), Some("!b"));
    assert_eq!(app.composer.text(), "waiting in beta");
    assert_eq!(typing(&mut commands), ["Typing(!a, false)"]);
}

/// Esc on a command written over a draft (kept aside meanwhile), or on an
/// `/upload` command, brings the draft back: put back, not typed, so no typing
/// notice. Before, the room was told we were typing.
#[test]
fn a_draft_back_from_a_command_given_up_is_no_typing() {
    let (mut app, _terminal, mut commands) = connected();
    let typing = |commands: &mut tokio::sync::mpsc::UnboundedReceiver<MatrixCmd>| {
        drain(commands)
            .into_iter()
            .filter(|seen| seen.starts_with("Typing"))
            .collect::<Vec<_>>()
    };
    app.perform(Action::Focus(Pane::Composer));
    app.composer.set_text("real draft");
    app.stash_draft_for_command("/topic ");
    assert_eq!(app.composer.text(), "/topic ");
    app.typing_sent = None;
    drain(&mut commands);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "real draft");
    assert_eq!(typing(&mut commands), Vec::<String>::new());

    app.composer.set_text("/upload ");
    app.attach
        .merge_stashed_draft(("!a".to_owned(), None), "caption words".to_owned());
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "caption words");
    assert_eq!(typing(&mut commands), Vec::<String>::new());
}

#[test]
fn editing_keeps_the_draft_and_the_message_kind() {
    let (mut app, _terminal, mut commands) = connected();
    let mut emote = remote("2", "me", "waves");
    emote.kind = MsgKind::Emote;
    app.on_matrix(timeline(&app, vec![remote("1", "ann", "hi"), emote]));
    type_text(&mut app, "my draft");
    app.on_event(key(KeyCode::Up));
    drain(&mut commands);
    app.on_event(key(KeyCode::Char('e')));
    // An action is edited as an action, and editing is not announced as typing.
    assert_eq!(app.composer.text(), "/me waves");
    type_text(&mut app, "!");
    assert!(!drain(&mut commands).iter().any(|c| c.contains("true")));
    app.on_event(key(KeyCode::Backspace));
    // Cancelling brings the draft back.
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "my draft");
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    // So does sending the edit.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Char('e')));
    type_text(&mut app, " again");
    drain(&mut commands);
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).contains(&"Edit(!a)".to_owned()));
    assert_eq!(app.composer.text(), "my draft");
}
