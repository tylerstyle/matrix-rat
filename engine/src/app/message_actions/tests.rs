use crate::action::{Action, Pane};
use crate::app::tests::{
    alt_up, connected, drain, drawn, key, redraw, remote, timeline, type_text,
};
use crate::app::{App, ComposeMode};
use crate::input::KeyCode;
use crate::modal::Modal;
use crate::model::{ItemRef, MsgKind, Reaction, SendState};

#[test]
fn reply_edit_delete_react() {
    let (mut app, _) = drawn();
    // Reply to the newest message.
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.focus, Pane::Composer);
    assert!(matches!(app.compose_mode, ComposeMode::Reply(_)));
    type_text(&mut app, "congrats");
    app.on_event(key(KeyCode::Enter));
    let sent = app.rooms[0].messages.last().unwrap();
    assert_eq!(sent.reply_to.as_ref().unwrap().0, "dave");
    assert_eq!(app.compose_mode, ComposeMode::Normal);

    // Edit it.
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Char('e')));
    assert_eq!(app.composer.text(), "congrats");
    type_text(&mut app, "!");
    let count = app.rooms[0].messages.len();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[0].messages.len(), count);
    let edited = app.rooms[0].messages.last().unwrap();
    assert_eq!((edited.body.as_str(), edited.edited), ("congrats!", true));

    // React via standalone QuickReact pill, then un-react.
    app.on_event(alt_up());
    app.on_event(key(KeyCode::Char('r')));
    assert!(matches!(&app.modal, Some(Modal::QuickReact(_))));
    app.on_event(key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.focus, Pane::Timeline);
    let reactions = &app.rooms[0].messages.last().unwrap().reactions;
    assert_eq!((reactions.len(), reactions[0].key.as_str()), (1, "👍"));
    assert!(app.composer.is_empty());
    app.on_event(key(KeyCode::Char('r')));
    app.on_event(key(KeyCode::Enter));
    assert!(app.rooms[0].messages.last().unwrap().reactions.is_empty());
    // Typing any letter morphs QuickReact into full EmojiPicker carrying the query.
    app.on_event(key(KeyCode::Char('r')));
    type_text(&mut app, "rat");
    assert!(
        matches!(&app.modal, Some(Modal::Emoji(p)) if p.react_to.is_some() && p.query == "rat")
    );
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.rooms[0].messages.last().unwrap().reactions[0].key, "🐀");
    app.on_event(key(KeyCode::Char('r')));
    type_text(&mut app, "rat");
    app.on_event(key(KeyCode::Enter));
    app.on_event(key(KeyCode::Char('r')));
    app.on_event(key(KeyCode::Esc));
    assert!(app.rooms[0].messages.last().unwrap().reactions.is_empty());

    // Copying hands the text to the event loop.
    app.on_event(key(KeyCode::Char('c')));
    assert_eq!(
        app.pending_copy.as_deref().map(String::as_str),
        Some("congrats!")
    );

    // Delete own, refuse to delete or edit someone else's.
    app.on_event(key(KeyCode::Delete));
    assert_eq!(app.rooms[0].messages.len(), count - 1);
    assert_eq!(app.rooms[0].messages.last().unwrap().sender, "dave");
    app.on_event(key(KeyCode::Delete));
    app.on_event(key(KeyCode::Char('e')));
    assert_eq!(app.rooms[0].messages.len(), count - 1);
    assert_eq!(app.focus, Pane::Timeline);
    assert!(app.toast.is_some());
}

/// A send of ours whose file was lost (a reload of the page in the browser): the
/// status line offers no "try again", Enter does not try it again but says what
/// works, and Del discards it, as any message that was not sent.
#[test]
fn a_lost_send_is_discarded_not_tried_again() {
    let (mut app, mut terminal, mut commands) = connected();
    let mut lost = remote("9", "me", "clip.mp4");
    lost.state = SendState::Failed;
    lost.item = Some(ItemRef::Transaction("txn1".into()));
    lost.send_error =
        Some("the file was lost when the page reloaded. Discard this message, then attach the file again.".into());
    lost.send_lost = true;
    app.on_matrix(timeline(&app, vec![lost]));
    drain(&mut commands);
    app.on_event(key(KeyCode::Up));
    redraw(&mut app, &mut terminal);
    let screen = format!("{}", terminal.backend());
    let status = screen.lines().last().unwrap();
    assert!(!status.contains("try again"), "{status}");
    assert!(status.contains("Del discard"), "{status}");
    app.on_event(key(KeyCode::Enter));
    assert!(drain(&mut commands).is_empty(), "nothing tried again");
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    let toast = app
        .toast
        .as_ref()
        .map(|(text, _)| text.as_str())
        .unwrap_or("");
    assert!(
        toast.starts_with("Not sent: the file was lost")
            && toast.ends_with("Discard this message, then attach the file again."),
        "{toast}"
    );
    app.on_event(key(KeyCode::Delete));
    assert_eq!(drain(&mut commands), ["Redact(!a)"]);
}

/// Discard (Del) on a message of ours that was not sent takes it out of the
/// send queue and puts its text back into the composer, above what is there. Before,
/// one click lost it. A message that went out is deleted as before.
#[test]
fn a_discarded_message_that_was_not_sent_comes_back_into_the_composer() {
    let (mut app, _terminal, mut commands) = connected();
    let mut failed = remote("9", "me", "the words I wrote");
    failed.state = SendState::Failed;
    failed.item = Some(ItemRef::Transaction("txn1".into()));
    let mut waiting = remote("10", "me", "waves");
    waiting.kind = MsgKind::Emote;
    waiting.state = SendState::Sending;
    waiting.item = Some(ItemRef::Transaction("txn2".into()));
    app.on_matrix(timeline(&app, vec![failed, waiting]));
    type_text(&mut app, "since");
    drain(&mut commands);
    app.timeline.selected = Some(0);
    app.perform(Action::Delete);
    assert_eq!(
        drain(&mut commands),
        ["Redact(!a)", "SaveDraft(!a, 24 bytes)"]
    );
    assert_eq!(app.composer.text(), "the words I wrote\n\nsince");
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _)| text == "Discarded: the text is back in the composer")
    );

    app.composer.take();
    app.timeline.selected = Some(1);
    app.perform(Action::Delete);
    assert_eq!(app.composer.text(), "/me waves");

    // Sent: deleted, nothing comes back.
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(timeline(&app, vec![remote("11", "me", "out there")]));
    drain(&mut commands);
    app.timeline.selected = Some(0);
    app.perform(Action::Delete);
    assert_eq!(drain(&mut commands), ["Redact(!a)"]);
    assert_eq!(app.composer.text(), "");
}

/// Discarded, a message of ours that was not sent comes back as it would be typed
/// again: a notice as `/notice`, text that began with `/` escaped (else `//quit`,
/// sent as the text "/quit", would come back as the command). A picture, a sticker
/// or a poll puts nothing into the composer (what stands for them there is no
/// message), and Del again on the same one, before the timeline shows it gone, puts
/// nothing back a second time.
#[test]
fn a_discarded_message_comes_back_only_as_it_would_be_typed_again() {
    let unsent = |id: &str, body: &str| {
        let mut message = remote(id, "me", body);
        message.state = SendState::Failed;
        message.item = Some(ItemRef::Transaction(format!("txn{id}")));
        message
    };
    let picture = |sticker: bool| crate::model::ImageInfo {
        key: String::new(),
        source: crate::model::ImageSource::Demo,
        name: "photo.png".into(),
        caption: None,
        dimensions: None,
        size: None,
        mime: None,
        sticker,
        blurhash: None,
        animated: None,
    };
    let mut notice = unsent("1", "Heads up");
    notice.kind = MsgKind::Notice;
    let slash = unsent("2", "/quit");
    let mut image = unsent("3", "🖼  photo.png");
    image.image = Some(picture(false));
    let mut sticker = unsent("4", "[sticker] wave");
    sticker.image = Some(picture(true));
    let mut poll = unsent("5", "Lunch?\n1. Pizza\n2. Soup");
    poll.poll = Some(crate::model::PollInfo::default());
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(timeline(&app, vec![notice, slash, image, sticker, poll]));
    drain(&mut commands);
    let discard = |app: &mut App, index: usize| {
        app.timeline.selected = Some(index);
        app.perform(Action::Delete);
        app.composer.take()
    };

    assert_eq!(discard(&mut app, 0), "/notice Heads up");
    assert_eq!(discard(&mut app, 1), "//quit");
    for index in 2..5 {
        app.toast = None;
        assert_eq!(discard(&mut app, index), "", "{index}");
        assert!(app.toast.is_none(), "{index}");
    }
    assert_eq!(
        drain(&mut commands)
            .iter()
            .filter(|command| command.starts_with("Redact"))
            .count(),
        5
    );

    // Del twice on one (its text, back, changed meanwhile): deleted again, its text
    // back once. Not again above what it became.
    let (mut app, _terminal, mut commands) = connected();
    app.on_matrix(timeline(&app, vec![unsent("6", "the words I wrote")]));
    drain(&mut commands);
    app.timeline.selected = Some(0);
    app.perform(Action::Delete);
    assert_eq!(app.composer.text(), "the words I wrote");
    app.composer.set_text("the words I wrote, and more");
    app.perform(Action::Delete);
    assert_eq!(app.composer.text(), "the words I wrote, and more");
    assert_eq!(
        drain(&mut commands),
        ["Redact(!a)", "SaveDraft(!a, 17 bytes)", "Redact(!a)"]
    );
}

/// A change of ours that could not be sent, on our own message or someone else's
/// (our reaction, our deletion as a moderator): Enter tries it again and Del throws
/// it away, not the reason popup nor the "only your own" toast; the status line
/// names what Del throws away.
#[test]
fn failed_changes_are_tried_again_or_discarded() {
    let (mut app, mut terminal, mut commands) = connected();
    let mut edited = remote("1", "me", "Fixed the typo");
    edited.edited = true;
    edited.edit_error = Some("not allowed in this room".into());
    let mut reacted = remote("2", "ann", "Ship it");
    reacted.reactions = vec![Reaction {
        key: "👍".into(),
        count: 1,
        own: true,
        failed: true,
    }];
    let mut deleted = remote("3", "ann", "Message deleted");
    deleted.kind = MsgKind::Redacted;
    deleted.delete_error = Some("not allowed in this room".into());
    let mut both = remote("4", "me", "Two things");
    both.edit_error = Some("not allowed in this room".into());
    both.reactions = reacted.reactions.clone();
    let mut voted = remote("5", "ann", "Where?");
    voted.poll = Some(crate::model::PollInfo::default());
    voted.vote_error = Some("not allowed in this room".into());
    app.on_matrix(timeline(&app, vec![edited, reacted, deleted, both, voted]));
    // Someone else's message would ask for a reason here.
    app.rooms[app.active].power.can_redact_other = true;
    drain(&mut commands);
    app.on_event(key(KeyCode::Up));
    for (index, hint) in [
        (4, "discard vote"),
        (3, "discard"),
        (2, "keep message"),
        (1, "remove reaction"),
        (0, "discard edit"),
    ] {
        app.timeline.selected = Some(index);
        redraw(&mut app, &mut terminal);
        let screen = format!("{}", terminal.backend());
        let status = screen.lines().last().unwrap();
        assert!(status.contains("try again"), "{status}");
        assert!(status.contains(&format!("Del {hint}")), "{status}");
        app.on_event(key(KeyCode::Enter));
        app.on_event(key(KeyCode::Delete));
        assert_eq!(
            drain(&mut commands),
            ["Retry(!a)", "Discard(!a)"],
            "{index}"
        );
        assert!(app.modal.is_none(), "no reason popup");
        assert!(app.toast.is_none(), "no toast");
        assert_eq!(app.compose_mode, ComposeMode::Normal);
    }
    // Once nothing failed, Del on someone else's message asks for a reason again.
    app.rooms[app.active].messages[1].reactions[0].failed = false;
    app.timeline.selected = Some(1);
    app.on_event(key(KeyCode::Delete));
    assert!(app.modal.is_some());
    assert!(drain(&mut commands).is_empty());
}
