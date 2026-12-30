use crate::action::{Action, Pane};
use crate::app::attach::tests::{
    click, connected, find, key, paths, remote, screen, sent, toast, type_text,
};
use crate::app::{App, ComposeMode};
use crate::format::Outgoing;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::MatrixCmd;
use crate::upload::tests::Scratch;

#[test]
fn the_upload_command_with_tab_completion_keeps_the_draft() {
    let clock = crate::time::given::GivenClock::start();
    let scratch = Scratch::new("app-command");
    let cat = scratch.file("photos/cat picture.png", b"12345");
    scratch.file("photos/car.png", b"1");
    let dir = scratch.0.display().to_string();
    let (mut app, mut commands) = connected();
    type_text(&mut app, "my caption");

    // Alt-A puts the draft aside for the command.
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('a'),
        KeyModifiers::ALT,
    )));
    assert_eq!(app.composer.text(), "/upload ");
    type_text(&mut app, &format!("{dir}/ph"));
    app.on_event(key(KeyCode::Tab));
    assert_eq!(app.composer.text(), format!("/upload {dir}/photos/"));
    assert_eq!(app.focus, Pane::Composer);
    // Two candidates: completed as far as they agree, and both named.
    app.on_event(key(KeyCode::Tab));
    assert_eq!(app.composer.text(), format!("/upload {dir}/photos/ca"));
    assert_eq!(toast(&app), "car.png  cat picture.png");
    type_text(&mut app, "t");
    app.on_event(key(KeyCode::Tab));
    assert_eq!(
        app.composer.text(),
        format!("/upload {dir}/photos/cat picture.png")
    );
    type_text(&mut app, "x");
    app.on_event(key(KeyCode::Tab));
    assert_eq!(toast(&app), "No file or folder matches");
    app.on_event(key(KeyCode::Backspace));

    // Enter attaches (it does not send) and the draft is back as the caption.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(paths(&app), std::slice::from_ref(&cat));
    assert_eq!(app.composer.text(), "my caption");
    assert!(sent(&mut commands).is_empty());
    // (Another press, and not the same one held down.)
    clock.pass(crate::verify::GUARD);
    app.on_event(key(KeyCode::Enter));
    let commands_sent = sent(&mut commands);
    assert_eq!(commands_sent.len(), 1);
    assert_eq!(commands_sent[0].1, [cat]);
    assert!(matches!(
        &commands_sent[0].2,
        Some(Outgoing::Text { plain, .. }) if plain == "my caption"
    ));

    // Mistakes are explained and the command stays; Esc gives it up.
    type_text(&mut app, "draft");
    app.perform(Action::Attach);
    app.on_event(key(KeyCode::Enter));
    assert!(toast(&app).contains("needs the path"));
    type_text(&mut app, &dir);
    app.on_event(key(KeyCode::Enter));
    assert!(toast(&app).contains("is a folder"));
    assert!(app.composer.text().starts_with("/upload "));
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "draft");
    assert!(app.attachments().is_empty());
    // `/file` is the same command, and Tab after the bare name adds the space.
    app.composer.set_text("/file");
    app.on_event(key(KeyCode::Tab));
    assert_eq!(app.composer.text(), "/file ");
    // Anywhere else Tab still moves between the panes.
    app.composer.set_text("words");
    app.on_event(key(KeyCode::Tab));
    assert_eq!(app.focus, Pane::Sidebar);
    assert!(sent(&mut commands).is_empty());
}

#[test]
fn the_paperclip_and_the_demo() {
    let scratch = Scratch::new("app-demo");
    let notes = scratch.file("notes.txt", b"hello");
    let mut app = App::demo();
    let shown = screen(&mut app, 100, 30);
    let (column, row) = find(&shown, "📎");
    app.on_event(click(column, row));
    assert_eq!(app.composer.text(), "/upload ");
    type_text(&mut app, &notes.display().to_string());
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.attachments().len(), 1);
    type_text(&mut app, "for you");
    let before = app.rooms[0].messages.len();
    app.on_event(key(KeyCode::Enter));
    let messages = &app.rooms[0].messages;
    assert_eq!(messages.len(), before + 1);
    assert_eq!(messages[before].body, "📎 notes.txt · 5 B\nfor you");
    assert!(app.attachments().is_empty());
}

#[test]
fn files_and_upload_drafts_stay_with_their_room_or_thread() {
    let scratch = Scratch::new("app-thread");
    let in_room = scratch.file("room.txt", b"r");
    let in_thread = scratch.file("thread.txt", b"t");
    let (mut app, mut commands) = connected();

    // Attached in the room, with an `/upload` command begun over a draft.
    app.on_event(InputEvent::Paste(in_room.display().to_string()));
    type_text(&mut app, "room draft");
    app.perform(Action::Attach);
    assert_eq!(app.composer.text(), "/upload ");

    // The thread shows none of it, and Enter there sends no file.
    app.open_thread(0);
    assert!(app.thread_open());
    assert!(app.attachments().is_empty());
    assert!(!screen(&mut app, 80, 24).contains("room.txt"));
    type_text(&mut app, "thread words");
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());

    // Attached in the thread; its own `/upload` draft is its own.
    app.on_event(InputEvent::Paste(in_thread.display().to_string()));
    assert_eq!(paths(&app), std::slice::from_ref(&in_thread));
    type_text(&mut app, "thread draft");
    app.perform(Action::Attach);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "thread draft");

    // Back in the room: its file, its command, and its draft behind that.
    app.close_thread();
    assert_eq!(paths(&app), std::slice::from_ref(&in_room));
    assert!(!screen(&mut app, 80, 24).contains("thread.txt"));
    assert_eq!(app.composer.text(), "/upload ");
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "room draft");
    while commands.try_recv().is_ok() {}
    app.on_event(key(KeyCode::Enter));
    // Not wrapped: it goes to the room.
    let Ok(MatrixCmd::SendFiles { files, .. }) = commands.try_recv() else {
        panic!("the room's file was not sent to the room");
    };
    assert_eq!(files, std::slice::from_ref(&in_room));
    assert!(app.attachments().is_empty());

    // The thread still has its file, and sends it into the thread.
    app.open_thread(0);
    assert_eq!(paths(&app), std::slice::from_ref(&in_thread));
    while commands.try_recv().is_ok() {}
    app.composer.take();
    app.on_event(key(KeyCode::Enter));
    let Ok(MatrixCmd::InThread { root, command }) = commands.try_recv() else {
        panic!("the files were not sent into the thread");
    };
    assert_eq!(root, "$one");
    let MatrixCmd::SendFiles { files, .. } = *command else {
        panic!("not a file command");
    };
    assert_eq!(files, std::slice::from_ref(&in_thread));
    app.close_thread();
    assert!(app.attachments().is_empty());
}

#[test]
fn ctrl_c_drops_and_edits_around_the_upload_command() {
    let scratch = Scratch::new("app-edges");
    let notes = scratch.file("notes.txt", b"hello");
    let (mut app, mut commands) = connected();
    let ctrl_c = || InputEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));

    // Ctrl-C on an `/upload` command forgets the draft that was put aside for it.
    type_text(&mut app, "old draft");
    app.perform(Action::Attach);
    app.on_event(ctrl_c());
    assert!(app.composer.is_empty());
    app.perform(Action::Attach);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.composer.text(), "");

    // A file dropped while the command is being typed answers it.
    type_text(&mut app, "caption");
    app.perform(Action::Attach);
    type_text(&mut app, "/some/where");
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    assert_eq!(app.attachments().len(), 1);
    assert_eq!(app.composer.text(), "caption");
    app.composer.take();

    // An edit is sent as an edit although a file is waiting, and Tab and Esc
    // mean what they always mean while editing.
    let mut own = remote("mine", "typo");
    own.own = true;
    app.rooms[0].messages.push(own);
    app.timeline.selected = Some(2);
    app.perform(Action::Edit);
    app.composer.set_text("fixed");
    while commands.try_recv().is_ok() {}
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Edit { .. })));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.attachments().len(), 1);
    app.timeline.selected = Some(2);
    app.perform(Action::Edit);
    app.composer.set_text("/upload ");
    app.on_event(key(KeyCode::Tab));
    assert_eq!(app.composer.text(), "/upload ");
    app.set_focus(Pane::Composer);
    app.on_event(key(KeyCode::Esc));
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert!(sent(&mut commands).is_empty());

    // A message that is a file cannot be edited (its text is not the message).
    let mut file = remote("file", "📎 report.pdf · 1 kB");
    file.own = true;
    file.file = Some(crate::model::Attachment {
        key: "mxc://example.org/report".to_owned(),
        name: "report.pdf".to_owned(),
        size: Some(1000),
        kind: crate::model::MediaKind::File,
        source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
            matrix_sdk::ruma::OwnedMxcUri::from("mxc://example.org/report"),
        )),
        audio: None,
        mime: None,
        gif_loop: false,
    });
    app.rooms[0].messages.push(file);
    app.timeline.selected = Some(3);
    app.perform(Action::Edit);
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(toast(&app), "This message cannot be edited");
}
