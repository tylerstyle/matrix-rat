use tokio::sync::mpsc::UnboundedReceiver;

use super::super::stepping::VIEWER_DELETED;
use super::{PALETTE_MESSAGE_CHANGED, PALETTE_MESSAGE_GONE};
use crate::action::Pane;
use crate::app::App;
use crate::app::composer::ComposeMode;
use crate::app::media::tests::{
    KEY, app_with, click, count_paginates, fetches, frame, key, loaded, named_image, picture,
    picture_cells, saved_files, screen, take_redacts, text, viewer_toast,
};
#[cfg(not(target_family = "wasm"))]
use crate::images::Graphics;
use crate::images::testing::{decoded, remote_image};
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::model::{ItemRef, MsgKind, SendState};

#[test]
fn viewer_opens_by_key_and_closes_with_escape() {
    let (mut app, mut terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![
            text("1", "before"),
            picture("2", remote_image(KEY, Some((320, 200)))),
        ],
    );
    app.on_matrix(loaded(320, 200));
    frame(&mut app, &mut terminal);
    fetches(&mut commands);

    // A message without a picture has nothing to open.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Up));
    assert_eq!(app.timeline.selected, Some(0));
    app.on_event(key(KeyCode::Char('o')));
    assert!(!app.images.viewer_open());

    app.on_event(key(KeyCode::Down));
    assert_eq!(app.timeline.selected, Some(1));
    app.on_event(key(KeyCode::Char('o')));
    assert!(app.images.viewer_open());
    frame(&mut app, &mut terminal);
    // The whole file is fetched; meanwhile the viewer says so and covers the rest.
    assert_eq!(fetches(&mut commands), ["FetchImage(full: true)"]);
    let shown = screen(&terminal);
    assert!(shown.contains("Loading cat.png"), "{shown}");
    assert!(shown.contains("cat.png · 320×200 · 2.0 kB"), "{shown}");
    assert!(!shown.contains("before"));
    assert!(picture_cells(terminal.backend().buffer()).is_empty());
    // Keys belong to the viewer while it is open.
    app.on_event(key(KeyCode::Char('r')));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(app.images.viewer_open());

    app.on_matrix(MatrixEvent::Image {
        key: KEY.into(),
        full: true,
        result: Ok(decoded(1600, 1000)),
    });
    frame(&mut app, &mut terminal);
    let shown = screen(&terminal);
    assert!(!shown.contains("Loading"));
    assert!(shown.contains("cat.png · 1600×1000 · 2.0 kB"), "{shown}");
    // As large as fits into 78x28 cells: limited by the height, 1600x1000 at
    // 10x20 per cell is 78x25 after scaling by the width.
    let cells = picture_cells(terminal.backend().buffer());
    assert_eq!(cells.len(), 78 * 25, "{shown}");

    app.on_event(key(KeyCode::Esc));
    assert!(!app.images.viewer_open());
    frame(&mut app, &mut terminal);
    assert!(screen(&terminal).contains("before"));
    // Back in the timeline, with the message still selected.
    assert_eq!(app.focus, Pane::Timeline);
    assert_eq!(app.timeline.selected, Some(1));
    assert_eq!(picture_cells(terminal.backend().buffer()).len(), 32 * 10);
}

#[test]
fn viewer_opens_and_closes_by_click_and_reports_failure() {
    let (mut app, mut terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![picture("1", remote_image(KEY, Some((320, 200))))],
    );
    app.on_matrix(loaded(320, 200));
    frame(&mut app, &mut terminal);
    fetches(&mut commands);
    let (x, y) = picture_cells(terminal.backend().buffer())[40];
    app.on_event(click(x, y));
    assert!(app.images.viewer_open());
    assert_eq!(app.timeline.selected, Some(0));
    frame(&mut app, &mut terminal);
    assert_eq!(fetches(&mut commands), ["FetchImage(full: true)"]);

    app.on_matrix(MatrixEvent::Image {
        key: KEY.into(),
        full: true,
        result: Err("too large to show (34 MB)".into()),
    });
    frame(&mut app, &mut terminal);
    assert!(screen(&terminal).contains("cat.png: too large to show (34 MB)"));

    // The wheel does not scroll what is behind; a click anywhere closes.
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 40,
        row: 10,
        modifiers: KeyModifiers::NONE,
    }));
    assert_eq!(app.timeline.scroll, 0);
    app.on_event(click(40, 10));
    assert!(!app.images.viewer_open());
}

/// A key that stays down as a browser tells it: the press, and then that it is held. What
/// was saved meanwhile, each file being there before the key comes again.
fn hold(app: &mut App, commands: &mut UnboundedReceiver<MatrixCmd>, code: KeyCode) -> usize {
    let mut saved = 0;
    for time in 0..6 {
        let kind = match time {
            0 => KeyEventKind::Press,
            _ => KeyEventKind::Repeat,
        };
        let plain = KeyEvent::new(code, KeyModifiers::NONE);
        app.on_event(InputEvent::Key(KeyEvent { kind, ..plain }));
        saved += saved_files(commands).len();
        app.saving.clear();
    }
    saved
}

#[test]
fn a_held_key_opens_or_closes_a_picture_and_saves_it_once() {
    let messages = [("1", "p1"), ("2", "p2"), ("3", "p3")]
        .map(|(id, key)| picture(id, named_image(&format!("mxc://example.org/{key}"), key)));
    let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), messages.to_vec());
    app.download_dir = "/tmp/matrix-rat-never-written".to_owned();
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(2);

    let mut hold = |app: &mut App, code| hold(app, &mut commands, code);
    assert_eq!(hold(&mut app, KeyCode::Char('s')), 1);
    assert_eq!(hold(&mut app, KeyCode::Char('O')), 1);
    assert_eq!(hold(&mut app, KeyCode::Char('o')), 0);
    assert!(app.images.viewer_open());
    assert_eq!(hold(&mut app, KeyCode::Char('s')), 1);
    assert_eq!(hold(&mut app, KeyCode::Char('O')), 1);
    // On through the pictures, as far as they go.
    hold(&mut app, KeyCode::Left);
    let shown = app.images.viewer_info().map(|info| info.name.clone());
    assert_eq!(shown.as_deref(), Some("p1"));
    hold(&mut app, KeyCode::Char('o'));
    assert!(!app.images.viewer_open());
}

#[test]
fn timeline_viewer_stepping_moves_selection_for_palette_delete_and_esc() {
    let mut pic_b = picture("b", named_image("mxc://example.org/b", "older-b.png"));
    pic_b.own = true;
    let mut pic_a = picture("a", named_image("mxc://example.org/a", "newer-a.png"));
    pic_a.own = true;
    let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![pic_b, pic_a]);
    let _ = fetches(&mut commands);

    // Open newer picture A (index 1), then step left to older picture B (index 0).
    assert!(app.open_image(1));
    assert_eq!(app.timeline.selected, Some(1));
    app.on_event(key(KeyCode::Left));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/b")
    );
    assert_eq!(app.timeline.selected, Some(0));
    // Intermediate steps do not scroll the hidden timeline; Esc reveals once.
    assert!(!app.timeline.reveal_selected);

    // Esc returns straight to the chat with B (not A!) selected and revealed.
    app.on_event(key(KeyCode::Esc));
    assert!(!app.images.viewer_open());
    assert_eq!(app.timeline.selected, Some(0));
    assert!(app.timeline.reveal_selected);

    // Re-open A, step via swipe to B, open Command Palette, pick "Delete message":
    // MatrixCmd::Redact MUST target B (`$evb`), NEVER A (`$eva`)!
    assert!(app.open_image(1));
    app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
        true,
    )));
    assert_eq!(app.timeline.selected, Some(0));
    app.perform(crate::action::Action::OpenPalette);
    assert!(matches!(app.modal, Some(crate::modal::Modal::Palette(_))));
    for ch in "delete message".chars() {
        app.on_event(key(KeyCode::Char(ch)));
    }
    app.on_event(key(KeyCode::Enter));
    let redacted: Vec<ItemRef> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|cmd| match cmd {
            MatrixCmd::Redact { item, .. } => Some(item),
            _ => None,
        })
        .collect();
    assert_eq!(redacted, vec![ItemRef::Event("$evb".to_owned())]);
}

#[test]
fn viewer_step_shell_command_ignored_when_help_or_palette_covers_viewer() {
    let (mut app, _terminal, _commands) = app_with(
        Graphics::halfblocks(),
        vec![
            picture("p1", named_image("mxc://example.org/p1", "one.png")),
            picture("p2", named_image("mxc://example.org/p2", "two.png")),
        ],
    );
    assert!(app.open_image(1));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );

    // Help (F1) covers viewer -> ShellCommand::ViewerStep does nothing!
    app.on_event(key(KeyCode::F(1)));
    assert!(app.help_open);
    assert!(!app.viewer_interactive());
    app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
        true,
    )));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );
    app.on_event(key(KeyCode::Esc));
    assert!(!app.help_open);

    // Command Palette (Ctrl-P) covers viewer -> ShellCommand::ViewerStep does nothing!
    app.perform(crate::action::Action::OpenPalette);
    assert!(app.modal.is_some());
    assert!(!app.viewer_interactive());
    app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
        true,
    )));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());

    // Once uncovered, ShellCommand::ViewerStep steps cleanly to p1!
    assert!(app.viewer_interactive());
    app.on_event(InputEvent::Shell(crate::input::ShellCommand::ViewerStep(
        true,
    )));
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );
}

#[test]
fn palette_freezes_target_and_holds_automatic_steps_under_popups() {
    let mut p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
    p1.own = true;
    let mut p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
    p2.own = true;
    let p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));

    // (a) Dig completes while Command Palette is open over own p2: viewer must NOT
    //     auto-step to own p1 under the palette, and Delete MUST target $evp2, NEVER $evp1!
    let (mut app, _terminal, mut commands) =
        app_with(Graphics::halfblocks(), vec![p2.clone(), p3.clone()]);
    app.timeline.reached_start = false;
    let generation = app.generation;
    assert!(app.open_image(0));
    let _ = count_paginates(&mut commands);

    app.on_event(key(KeyCode::Left));
    assert_eq!(count_paginates(&mut commands), 1);
    assert!(app.viewer_loading_older());

    app.perform(crate::action::Action::OpenPalette);
    assert!(matches!(app.modal, Some(crate::modal::Modal::Palette(_))));

    // Older page arrives with own p1 while palette is open.
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p1.clone(), p2.clone(), p3.clone()],
        reached_start: false,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: false,
    });
    // Viewer stayed on p2 (held under palette), selection stayed on p2 (index 1).
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );
    assert_eq!(app.timeline.selected, Some(1));

    for ch in "delete message".chars() {
        app.on_event(key(KeyCode::Char(ch)));
    }
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        take_redacts(&mut commands),
        vec![ItemRef::Event("$evp2".to_owned())],
        "Delete must target the captured p2, never p1!"
    );

    // (b) Moderator redacts p2 in place while palette is open: fallback is held under
    //     the palette, and running Delete is REFUSED with the "changed" toast (never
    //     deletes p1!). Once the palette closes, fallback runs and preserves the toast.
    let (mut app, _terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![p1.clone(), p2.clone(), p3.clone()],
    );
    let generation = app.generation;
    assert!(app.open_image(1));
    app.perform(crate::action::Action::OpenPalette);
    let mut redacted_p2 = text("p2", "Message deleted");
    redacted_p2.kind = MsgKind::Redacted;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p1.clone(), redacted_p2, p3.clone()],
        reached_start: true,
        detached: None,
    });
    // Held while palette is open!
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );
    for ch in "delete message".chars() {
        app.on_event(key(KeyCode::Char(ch)));
    }
    app.on_event(key(KeyCode::Enter));
    assert!(
        take_redacts(&mut commands).is_empty(),
        "Delete on a message redacted under palette must be refused, never hit p1!"
    );
    assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_CHANGED);
    // Once palette closed, fallback ran cleanly to p1.
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );

    // (c) Closing palette with Esc after a dig arrived resumes the deferred step to p1!
    let (mut app, _terminal, mut commands) =
        app_with(Graphics::halfblocks(), vec![p2.clone(), p3.clone()]);
    app.timeline.reached_start = false;
    let generation = app.generation;
    assert!(app.open_image(0));
    let _ = count_paginates(&mut commands);
    app.on_event(key(KeyCode::Left));
    app.perform(crate::action::Action::OpenPalette);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p1, p2, p3],
        reached_start: true,
        detached: None,
    });
    app.on_matrix(MatrixEvent::Paginated {
        generation,
        reached_start: true,
    });
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p2")
    );
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );
    assert_eq!(app.timeline.selected, Some(0));
}

fn run_palette_action(app: &mut App, action: crate::action::Action) {
    let idx = match &app.modal {
        Some(crate::modal::Modal::Palette(palette)) => palette
            .filtered
            .iter()
            .position(|&entry_idx| {
                palette.entries[entry_idx].target == crate::palette::Target::Action(action)
            })
            .expect("action present in palette"),
        _ => panic!("palette not open"),
    };
    if let Some(crate::modal::Modal::Palette(palette)) = &mut app.modal {
        palette.place.selected = idx;
    }
    app.after_a_pause();
    app.on_event(key(KeyCode::Enter));
}

#[test]
fn palette_distinguishes_gone_changed_missing_target_and_redacted_viewer_save() {
    let mut p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
    p1.own = true;
    let mut p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
    p2.own = true;
    let mut p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));
    p3.own = true;

    // (a) Message vanishes (reset drops p2 outside the loaded window) while palette is
    //     open: Delete refuses with "no longer available", Save still works on p2's
    //     cached attachment, and the refusal flag does NOT leak to a later redaction.
    let (mut app, _terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![p1.clone(), p2.clone(), p3.clone()],
    );
    let generation = app.generation;
    assert!(app.open_image(1));
    app.perform(crate::action::Action::OpenPalette);
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation,
    });
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p3.clone()],
        reached_start: false,
        detached: None,
    });
    run_palette_action(&mut app, crate::action::Action::Delete);
    assert!(take_redacts(&mut commands).is_empty());
    assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_GONE);

    // Save over the still-shown detached p2 continues to work after a reset.
    app.perform(crate::action::Action::OpenPalette);
    run_palette_action(&mut app, crate::action::Action::Save);
    let saved: Vec<String> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|cmd| match cmd {
            MatrixCmd::SaveFile { file, .. } => Some(file.name),
            _ => None,
        })
        .collect();
    assert_eq!(saved, vec!["two.png"]);

    // Later when p2 comes back and gets redacted, the earlier refusal flag was already
    // consumed so the real "deleted or changed" toast is shown normally.
    let mut redacted_p2 = text("p2", "Message deleted");
    redacted_p2.kind = MsgKind::Redacted;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p1.clone(), redacted_p2.clone(), p3.clone()],
        reached_start: true,
        detached: None,
    });
    assert_eq!(viewer_toast(&app), VIEWER_DELETED);

    // (b) Save from the palette over a timeline picture redacted in place under the
    //     palette is refused with the "changed" toast and emits zero SaveFile commands.
    let (mut app, _terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![p1.clone(), p2.clone(), p3.clone()],
    );
    let generation = app.generation;
    assert!(app.open_image(1));
    app.perform(crate::action::Action::OpenPalette);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p1.clone(), redacted_p2, p3.clone()],
        reached_start: true,
        detached: None,
    });
    run_palette_action(&mut app, crate::action::Action::Save);
    let saves: usize = std::iter::from_fn(|| commands.try_recv().ok())
        .filter(|cmd| matches!(cmd, MatrixCmd::SaveFile { .. }))
        .count();
    assert_eq!(saves, 0, "redacted picture must not be saved via palette");
    assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_CHANGED);
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );

    // (c) Message still present whose send state changed (Sending echo -> Sent event
    //     with same id) or kind changed (Undecryptable -> Text) reports "changed",
    //     not "no longer available".
    let mut sending = text("echo", "still sending");
    sending.own = true;
    sending.state = SendState::Sending;
    sending.item = Some(ItemRef::Transaction("local-echo".to_owned()));
    let mut undecrypt = text("enc", "Unable to decrypt");
    undecrypt.kind = MsgKind::Undecryptable;
    let (mut app, _terminal, _commands) =
        app_with(Graphics::halfblocks(), vec![sending, undecrypt]);
    let generation = app.generation;
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(0);
    app.perform(crate::action::Action::OpenPalette);
    let mut sent = text("echo", "still sending");
    sent.own = true;
    sent.state = SendState::Sent;
    sent.item = Some(ItemRef::Event("$ev-echo".to_owned()));
    let decrypted = text("enc", "hello decrypted");
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![sent, decrypted],
        reached_start: true,
        detached: None,
    });
    run_palette_action(&mut app, crate::action::Action::Copy);
    assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_CHANGED);

    // Undecryptable -> Text under the palette also says "changed".
    let mut undecrypt2 = text("enc2", "Unable to decrypt");
    undecrypt2.kind = MsgKind::Undecryptable;
    let (mut app, _terminal, _commands) = app_with(Graphics::halfblocks(), vec![undecrypt2]);
    let generation = app.generation;
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(0);
    app.perform(crate::action::Action::OpenPalette);
    let decrypted2 = text("enc2", "plaintext now");
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![decrypted2],
        reached_start: true,
        detached: None,
    });
    run_palette_action(&mut app, crate::action::Action::MessageDetails);
    assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_CHANGED);
    assert!(app.modal.is_none());

    // (d) Any message-targeting action with no captured target (`message_target == None`)
    //     is refused with "no longer available", never falling through to timeline.selected.
    let (mut app, _terminal, mut commands) = app_with(Graphics::halfblocks(), vec![p1.clone()]);
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(0);
    app.perform(crate::action::Action::OpenPalette);
    if let Some(crate::modal::Modal::Palette(palette)) = &mut app.modal {
        palette.message_target = None;
    }
    run_palette_action(&mut app, crate::action::Action::Delete);
    assert!(take_redacts(&mut commands).is_empty());
    assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_GONE);

    // ContextMenu while timeline is focused is also message-targeting and refused when
    // no target was captured (does not open a message menu on the raw selection).
    app.perform(crate::action::Action::OpenPalette);
    if let Some(crate::modal::Modal::Palette(palette)) = &mut app.modal {
        palette.message_target = None;
    }
    run_palette_action(&mut app, crate::action::Action::ContextMenu);
    assert!(app.modal.is_none());
    assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_GONE);
    let _ = &mut commands;
}

#[test]
fn palette_refusal_flag_does_not_suppress_later_redaction_toast() {
    let mut p1 = picture("p1", named_image("mxc://example.org/p1", "one.png"));
    p1.own = true;
    let mut p2 = picture("p2", named_image("mxc://example.org/p2", "two.png"));
    p2.own = true;
    let p3 = picture("p3", named_image("mxc://example.org/p3", "three.png"));

    let (mut app, _terminal, mut commands) = app_with(
        Graphics::halfblocks(),
        vec![p1.clone(), p2.clone(), p3.clone()],
    );
    let generation = app.generation;
    assert!(app.open_image(1));
    app.perform(crate::action::Action::OpenPalette);

    // Reset drops p2 outside the loaded window (it stays shown as a picture), then
    // Delete refuses with PALETTE_MESSAGE_GONE while leaving that toast on screen.
    app.on_matrix(MatrixEvent::TimelineReset {
        room_id: "!a".into(),
        generation,
    });
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p3.clone()],
        reached_start: false,
        detached: None,
    });
    run_palette_action(&mut app, crate::action::Action::Delete);
    assert!(take_redacts(&mut commands).is_empty());
    assert_eq!(viewer_toast(&app), PALETTE_MESSAGE_GONE);

    // Immediately deliver a redaction Timeline with no intermediate toast: because the
    // one-shot refusal flag was already consumed when the palette closed, the real
    // redaction fallback MUST replace the old refusal toast with VIEWER_DELETED.
    let mut redacted_p2 = text("p2", "Message deleted");
    redacted_p2.kind = MsgKind::Redacted;
    app.on_matrix(MatrixEvent::Timeline {
        room_id: "!a".into(),
        generation,
        messages: vec![p1, redacted_p2, p3],
        reached_start: true,
        detached: None,
    });
    assert_eq!(viewer_toast(&app), VIEWER_DELETED);
    assert_eq!(
        app.images.viewer_info().map(|i| i.key.as_str()),
        Some("mxc://example.org/p1")
    );
}
