use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::action::Action;
use crate::input::{InputEvent, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use crate::matrix::{MatrixEvent, MatrixHandle};
use crate::model::Room;
use crate::time::given::GivenClock;
use crate::upload::tests::Scratch;

fn key(code: KeyCode) -> InputEvent {
    InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_event(key(KeyCode::Char(c)));
    }
}

fn remote(id: &str, body: &str) -> Message {
    Message {
        id: id.to_owned(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "ann".to_owned(),
        body: body.to_owned(),
        ..Message::default()
    }
}

/// Connected, with two rooms, the first one open.
fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
    let mut app = App::demo();
    let (handle, commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    let mut alpha = Room::new("!a", "Alpha", RoomKind::Room);
    alpha.messages = vec![remote("one", "first"), remote("two", "second")];
    app.rooms = vec![alpha, Room::new("!b", "Beta", RoomKind::Room)];
    app.active = 0;
    (app, commands)
}

type Sent = (String, Vec<PathBuf>, Option<Outgoing>, Option<String>);

/// The file commands sent so far; anything else sent is forgotten.
fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<Sent> {
    let mut seen = Vec::new();
    while let Ok(command) = commands.try_recv() {
        // From a thread the command arrives wrapped; one test looks at that itself.
        let command = match command {
            MatrixCmd::InThread { command, .. } => *command,
            command => command,
        };
        if let MatrixCmd::SendFiles {
            room_id,
            files,
            caption,
            reply_to,
            ..
        } = command
        {
            let files = files
                .into_iter()
                .map(|file| file.source.path().expect("a file on disk").to_owned())
                .collect();
            seen.push((room_id, files, caption, reply_to));
        }
    }
    seen
}

fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(text, _)| text.as_str())
}

fn paths(app: &App) -> Vec<PathBuf> {
    app.attachments()
        .iter()
        .map(|file| file.path().expect("a file on disk").to_owned())
        .collect()
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    format!("{}", terminal.backend())
}

fn find(screen: &str, needle: &str) -> (u16, u16) {
    for (row, line) in screen.lines().enumerate() {
        // Each row is printed in quotes; columns are counted in cells.
        if let Some(at) = line.find(needle) {
            let column = crate::text::width(&line[..at]) - 1;
            return (column as u16, row as u16);
        }
    }
    panic!("{needle:?} is not on the screen:\n{screen}");
}

fn click(column: u16, row: u16) -> InputEvent {
    InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn a_pasted_path_becomes_a_chip_and_enter_sends_it_with_the_caption() {
    let scratch = Scratch::new("app-paste");
    let notes = scratch.file("notes.txt", b"hello");
    let photo = scratch.file("my photo.png", &[0; 1500]);
    let (mut app, mut commands) = connected();
    type_text(&mut app, "look at **this**");

    // Dropped from a file manager while the room list has the focus.
    app.perform(Action::Focus(Pane::Sidebar));
    app.on_event(InputEvent::Paste(format!(
        "{}\n'{}'\n",
        notes.display(),
        photo.display()
    )));
    assert_eq!(paths(&app), [notes.clone(), photo.clone()]);
    assert_eq!(app.focus, Pane::Composer);
    // Not typed out, not put into the room filter, and nothing sent by itself.
    assert_eq!(app.composer.text(), "look at **this**");
    assert_eq!(app.sidebar.filter, "");
    assert!(sent(&mut commands).is_empty());
    let shown = screen(&mut app, 80, 24);
    assert!(shown.contains("📎 notes.txt · 5 B"), "{shown}");
    assert!(shown.contains("📎 my photo.png · 1.5 kB"), "{shown}");

    app.on_event(key(KeyCode::Enter));
    let commands = sent(&mut commands);
    let [(room, files, caption, reply_to)] = commands.as_slice() else {
        panic!("expected one command, got {}", commands.len());
    };
    assert_eq!(room, "!a");
    assert_eq!(files, &[notes, photo]);
    assert_eq!(
        caption,
        &Some(Outgoing::Text {
            plain: "look at **this**".into(),
            html: Some("look at <strong>this</strong>".into()),
            mentions: None,
        })
    );
    assert_eq!(reply_to, &None);
    // The composer is free again.
    assert!(app.attachments().is_empty());
    assert!(app.composer.is_empty());
}

#[test]
fn a_paste_that_is_not_only_files_is_text() {
    let scratch = Scratch::new("app-text");
    let notes = scratch.file("notes.txt", b"hello");
    let (mut app, mut commands) = connected();
    for paste in [
        "just words".to_owned(),
        format!("see {}", notes.display()),
        format!("{}/missing.txt", scratch.0.display()),
        scratch.0.display().to_string(),
    ] {
        app.composer.take();
        app.on_event(InputEvent::Paste(paste.clone()));
        assert_eq!(app.composer.text(), paste);
        assert!(app.attachments().is_empty());
    }
    // Without files waiting, Enter sends the text as a message, as ever.
    app.composer.set_text("just words");
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    assert!(app.composer.is_empty());

    // A path pasted into a popup's field is text for that field.
    app.perform(Action::OpenSettings);
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    assert!(app.attachments().is_empty());
}

#[test]
fn the_browsers_emoji_window_shows_the_caption_of_files_and_adds_to_it() {
    let scratch = Scratch::new("app-emoji-caption");
    let photo = scratch.file("photo.png", &[0; 1500]);
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(photo.display().to_string()));
    assert_eq!(paths(&app), [photo]);
    type_text(&mut app, "at the lake ");
    app.set_platform(crate::platform::Platform::Browser);
    app.perform(Action::OpenEmoji);
    let line = app.browser_emoji_state().unwrap().draft().unwrap();
    assert_eq!(
        (line.before.as_str(), line.after.as_str()),
        ("at the lake ", "")
    );
    let state = app.browser_emoji_state().unwrap();
    let (index, rev) = (state.selected, state.rev);
    app.emoji_pick_at(index, rev, true);
    let line = app.browser_emoji_state().unwrap().draft().unwrap();
    assert_eq!(line.before, "at the lake 😀");
    app.emoji_close();
    app.on_event(key(KeyCode::Enter));
    let commands = sent(&mut commands);
    let [(_, _, caption, _)] = commands.as_slice() else {
        panic!("expected one command, got {}", commands.len());
    };
    assert!(matches!(
        caption,
        Some(Outgoing::Text { plain, .. }) if plain == "at the lake 😀"
    ));
}

#[test]
fn files_without_a_caption_and_as_a_reply() {
    let scratch = Scratch::new("app-reply");
    let notes = scratch.file("notes.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    app.on_event(key(KeyCode::Enter));
    let first = sent(&mut commands);
    assert_eq!(first.len(), 1);
    assert_eq!((&first[0].2, &first[0].3), (&None, &None));

    // Replying to "second": the file goes out as the reply.
    app.timeline.selected = Some(1);
    app.perform(Action::Reply);
    assert_eq!(app.compose_mode, ComposeMode::Reply(1));
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    type_text(&mut app, "here");
    app.on_event(key(KeyCode::Enter));
    let second = sent(&mut commands);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].3.as_deref(), Some("$two"));
    assert_eq!(app.compose_mode, ComposeMode::Normal);

    // A /me action or an unknown command is no caption; everything stays.
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    for (text, reason) in [
        ("/me waves", "A caption cannot be a /me action"),
        ("/notice status", "A caption cannot be a /notice"),
        ("/nosuch thing", "Unknown command /nosuch"),
    ] {
        app.composer.set_text(text);
        app.on_event(key(KeyCode::Enter));
        assert!(toast(&app).starts_with(reason), "{}", toast(&app));
        assert_eq!(app.composer.text(), text);
        assert_eq!(app.attachments().len(), 1);
    }
    assert!(sent(&mut commands).is_empty());
}

#[test]
fn chips_come_off_by_click_backspace_and_ctrl_c() {
    let scratch = Scratch::new("app-remove");
    let files: Vec<PathBuf> = ["a.txt", "b.txt", "c.txt"]
        .iter()
        .map(|name| scratch.file(name, b"x"))
        .collect();
    let (mut app, mut commands) = connected();
    let all = files
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(" ");
    app.on_event(InputEvent::Paste(all.clone()));
    assert_eq!(paths(&app), files);
    // The same file twice is one chip.
    app.on_event(InputEvent::Paste(files[0].display().to_string()));
    assert_eq!(app.attachments().len(), 3);
    assert_eq!(toast(&app), "a.txt is already attached");

    // The ✕ of the middle one.
    let shown = screen(&mut app, 80, 24);
    let (name, row) = find(&shown, "b.txt");
    let line = shown.lines().nth(row as usize).unwrap();
    let close = crate::text::width(&line[..line.find('✕').unwrap()]) as u16 - 1;
    assert!(close > name);
    app.on_event(click(close, row));
    assert_eq!(paths(&app), [files[0].clone(), files[2].clone()]);

    // Backspace edits the text first; in an empty message it takes the last file.
    type_text(&mut app, "ab");
    app.on_event(key(KeyCode::Backspace));
    assert_eq!(app.composer.text(), "a");
    assert_eq!(app.attachments().len(), 2);
    app.on_event(key(KeyCode::Backspace));
    app.on_event(key(KeyCode::Backspace));
    assert_eq!(paths(&app), [files[0].clone()]);

    // Ctrl-C clears the draft and what is attached to it.
    app.on_event(InputEvent::Paste(all));
    type_text(&mut app, "caption");
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    assert!(app.composer.is_empty());
    assert!(app.attachments().is_empty());
    assert!(sent(&mut commands).is_empty());
    // With nothing left, Enter does nothing.
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
}

#[test]
fn files_larger_than_the_server_accepts_are_refused() {
    let scratch = Scratch::new("app-limit");
    let small = scratch.file("small.bin", &[0; 900]);
    let big = scratch.file("big.bin", &[0; 2500]);
    let (mut app, mut commands) = connected();
    app.on_matrix(MatrixEvent::UploadLimit(1000));

    app.on_event(InputEvent::Paste(format!(
        "{} {}",
        small.display(),
        big.display()
    )));
    assert_eq!(paths(&app), std::slice::from_ref(&small));
    assert_eq!(
        toast(&app),
        "big.bin is too large: 2.5 kB, the server takes up to 1.0 kB"
    );
    app.composer.set_text(&format!("/upload {}", big.display()));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.attachments().len(), 1);
    assert!(toast(&app).starts_with("big.bin is too large: 2.5 kB"));
    // The command stays, to be corrected.
    assert!(app.composer.text().starts_with("/upload "));
    app.composer.take();

    // The file grew after it was attached: refused when sending, and kept.
    std::fs::write(&small, [0; 1200]).unwrap();
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    assert!(toast(&app).starts_with("small.bin is too large: 1.2 kB"));
    assert_eq!(app.attachments().len(), 1);
    // Gone altogether: the same.
    std::fs::remove_file(&small).unwrap();
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    assert_eq!(toast(&app), "small.bin does not exist");
    assert_eq!(app.attachments().len(), 1);
}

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
fn chips_stay_with_their_room_and_editing_takes_no_files() {
    let scratch = Scratch::new("app-rooms");
    let notes = scratch.file("notes.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    assert_eq!(app.attachments().len(), 1);

    app.open_room(1);
    assert!(app.attachments().is_empty());
    type_text(&mut app, "hi");
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    app.open_room(0);
    assert_eq!(paths(&app), std::slice::from_ref(&notes));

    // While a message is being edited, a path is text and Alt-A is refused.
    app.clear_attachments();
    let mut own = remote("mine", "typo");
    own.own = true;
    app.rooms[0].messages.push(own);
    app.timeline.selected = Some(2);
    app.perform(Action::Edit);
    assert!(matches!(app.compose_mode, ComposeMode::Edit(2)));
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    assert!(app.attachments().is_empty());
    assert!(app.composer.text().ends_with("notes.txt"));
    app.perform(Action::Attach);
    assert_eq!(toast(&app), "Finish editing before attaching a file");

    // Logging out forgets files that were waiting.
    app.perform(Action::CancelCompose);
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    assert_eq!(app.attachments().len(), 1);
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    app.modal = None;
    app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
    assert!(app.attachments().is_empty());
    assert_eq!(app.attach.limit, None);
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
fn chips_on_screen() {
    let mut app = App::demo();
    let room = app.rooms[0].id.clone();
    let file = |name: &str, size: u64| Chosen {
        source: Source::Path(PathBuf::from(format!("/nowhere/{name}"))),
        name: name.to_owned(),
        size,
    };
    let room = (room, None);
    app.attach.pending.insert(
        room.clone(),
        vec![
            file("holiday.jpg", 1_234_567),
            file(
                "a rather long file name that will not fit into a narrow window.pdf",
                88,
            ),
        ],
    );
    insta::assert_snapshot!("chips", screen(&mut app, 70, 14));
    app.composer.insert("With a caption");
    app.timeline.selected = Some(1);
    app.compose_mode = ComposeMode::Reply(1);
    app.attach.pending.get_mut(&room).unwrap().extend([
        file("three.txt", 3),
        file("four.txt", 4),
        file("five.txt", 5),
    ]);
    insta::assert_snapshot!("chips_many", screen(&mut app, 70, 16));
    // Nothing breaks when there is no room for them.
    for (width, height) in [(1, 1), (10, 4), (20, 6), (30, 3), (61, 5)] {
        screen(&mut app, width, height);
    }
}

#[test]
fn nothing_is_pasted_behind_the_help_or_the_picture_viewer() {
    let scratch = Scratch::new("app-covered");
    let notes = scratch.file("notes.txt", b"hello");
    let mut app = App::demo();
    app.perform(Action::ToggleHelp);
    for paste in [notes.display().to_string(), "words".to_owned()] {
        app.on_event(InputEvent::Paste(paste));
        assert!(app.attachments().is_empty());
        assert!(app.composer.is_empty());
    }
    app.perform(Action::ToggleHelp);

    // The demo's picture, opened in the viewer.
    app.open_room(4);
    assert!(app.open_image(1));
    assert!(app.images.viewer_open());
    let focus = app.focus;
    for paste in [notes.display().to_string(), "words".to_owned()] {
        app.on_event(InputEvent::Paste(paste));
        assert!(app.attachments().is_empty());
        assert!(app.composer.is_empty());
        assert_eq!(app.focus, focus);
    }
    // Closed again, a drop attaches as ever.
    app.images.close_viewer();
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    assert_eq!(app.attachments().len(), 1);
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
fn files_that_are_not_on_screen_are_not_sent() {
    let scratch = Scratch::new("app-short");
    let files: Vec<PathBuf> = ["a.txt", "b.txt", "c.txt"]
        .iter()
        .map(|name| scratch.file(name, b"x"))
        .collect();
    let (mut app, mut commands) = connected();
    for file in &files {
        app.on_event(InputEvent::Paste(file.display().to_string()));
    }

    // One row for three files: the first by name, the others counted.
    let shown = screen(&mut app, 80, 5);
    assert!(shown.contains("📎 a.txt  +2 more"), "{shown}");
    assert!(!app.attach.hidden);

    // No row at all: Enter and ShellCommand::Submit both stay enabled and show the
    // same toast explaining why the attachments are not sent yet (L4).
    let shown = screen(&mut app, 80, 4);
    assert!(!shown.contains("a.txt"), "{shown}");
    assert!(app.attach.hidden);
    assert!(app.text_focus().unwrap().submit_enabled());
    app.on_event(InputEvent::Shell(crate::input::ShellCommand::Submit));
    assert!(sent(&mut commands).is_empty());
    assert!(toast(&app).starts_with("Make the window taller"));
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    assert!(toast(&app).starts_with("Make the window taller"));
    assert_eq!(app.attachments().len(), 3);

    // Tall enough again, it goes.
    screen(&mut app, 80, 24);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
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

/// Ctrl-C while an earlier message is being edited gives up the edit, as Esc
/// does: the draft put aside for it comes back with the files waiting with it.
/// Ctrl-C on that draft then clears both.
#[test]
fn ctrl_c_on_an_edit_keeps_the_drafts_files() {
    let scratch = Scratch::new("app-edit-files");
    let notes = scratch.file("notes.txt", b"hello");
    let (mut app, mut commands) = connected();
    let ctrl_c = || InputEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    type_text(&mut app, "caption");
    let mut own = remote("mine", "typo");
    own.own = true;
    app.rooms[0].messages.push(own);
    app.timeline.selected = Some(2);
    app.perform(Action::Edit);
    assert_eq!(app.compose_mode, ComposeMode::Edit(2));
    assert_eq!(app.composer.text(), "typo");
    app.on_event(ctrl_c());
    assert_eq!(app.compose_mode, ComposeMode::Normal);
    assert_eq!(app.composer.text(), "caption");
    assert_eq!(paths(&app), std::slice::from_ref(&notes));
    app.on_event(ctrl_c());
    assert!(app.composer.is_empty());
    assert!(app.attachments().is_empty());
    assert!(sent(&mut commands).is_empty());
}

#[test]
fn an_invitation_takes_no_files() {
    let scratch = Scratch::new("app-invite");
    let notes = scratch.file("notes.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.rooms[0].kind = RoomKind::Invite;
    // A path is text there, and the command and the key say why not.
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    assert!(app.attachments().is_empty());
    assert_eq!(app.composer.text(), notes.display().to_string());
    app.composer.take();
    app.perform(Action::Attach);
    assert!(app.composer.is_empty());
    assert_eq!(toast(&app), "Accept the invitation first");
    app.composer
        .set_text(&format!("/upload {}", notes.display()));
    app.on_event(key(KeyCode::Enter));
    assert!(app.attachments().is_empty());
    assert!(sent(&mut commands).is_empty());
}

/// A send stopped after its first file was in the send queue (the session ended):
/// the files after it were not sent, and the user is told how many, to attach them
/// again; the caption (gone with the first) does not come back. Not how many went:
/// one between that could not be sent did not (it was reported on its own), and was
/// counted. Before, they were put back and said to wait to be sent again, which the
/// end of the session undid at once: it clears the composer.
#[test]
fn files_not_reached_when_a_send_stopped_are_told_as_not_sent() {
    let scratch = Scratch::new("app-partly");
    let one = scratch.file("one.txt", b"one");
    let two = scratch.file("two.txt", b"two");
    let three = scratch.file("three.txt", b"three");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(format!(
        "{}\n{}\n{}",
        one.display(),
        two.display(),
        three.display()
    )));
    type_text(&mut app, "the caption");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    assert!(app.attachments().is_empty() && app.composer.is_empty());

    app.on_matrix(MatrixEvent::FilesPartlySent {
        send: app.attach.last_send(),
        from: 1,
        reason: "The connection stopped before it was sent".to_owned(),
    });
    assert!(paths(&app).is_empty());
    assert_eq!(app.composer.text(), "");
    assert_eq!(
        toast(&app),
        "The connection stopped before it was sent: 2 of 3 files were not sent. Attach \
         them again"
    );

    // Stopped at the third, the second could not be sent: one went, one was not
    // sent.
    app.on_event(InputEvent::Paste(format!(
        "{}\n{}\n{}",
        one.display(),
        two.display(),
        three.display()
    )));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    app.on_matrix(MatrixEvent::FilesPartlySent {
        send: app.attach.last_send(),
        from: 2,
        reason: "The connection stopped before it was sent".to_owned(),
    });
    assert_eq!(
        toast(&app),
        "The connection stopped before it was sent: 1 of 3 files was not sent. Attach it \
         again"
    );
}

/// The session ended while a file was put into the send queue: what is not known is not
/// claimed, and the user is told to look before it is sent again.
#[test]
fn a_file_that_may_have_been_sent_is_not_said_to_be_lost() {
    let scratch = Scratch::new("app-unsure");
    let names = ["one.txt", "two.txt", "three.txt"];
    let files = names.map(|name| scratch.file(name, b"hello"));
    let (mut app, mut commands) = connected();
    let mut send = |app: &mut App| {
        let all = files.each_ref().map(|path| path.display().to_string());
        app.on_event(InputEvent::Paste(all.join("\n")));
        type_text(app, "the caption");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
        app.attach.last_send()
    };
    for (from, says) in [
        (
            1,
            "2 of 3 files were not sent, but the first of them may have been. Look before \
             you attach them again",
        ),
        (
            2,
            "It is not known whether the last of 3 files was sent. Look before you attach \
             it again",
        ),
    ] {
        let send = send(&mut app);
        app.on_matrix(MatrixEvent::FilesUnsure { send, from });
        assert_eq!(toast(&app), says);
        assert!(paths(&app).is_empty() && app.composer.is_empty());
        assert!(!app.sends_out());
    }
    let send = send(&mut app);
    app.on_matrix(MatrixEvent::FilesUnsure { send, from: 0 });
    assert_eq!(
        toast(&app),
        "It is not known whether this was sent. Look before you send it again: the text is \
         back in the composer"
    );
    assert_eq!(app.composer.text(), "the caption");
    assert_eq!(paths(&app).len(), 3);
    assert!(!app.sends_out());
}

/// Files sent before a logout are numbered apart from those sent after it: a late
/// answer from the session that ended never gives back the next session's files or
/// caption. Before, the numbers started again at a logout.
#[test]
fn a_late_answer_from_before_a_logout_never_takes_the_next_sessions_files() {
    let scratch = Scratch::new("app-sends-logout");
    let notes = scratch.file("notes.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    type_text(&mut app, "before");
    app.on_event(key(KeyCode::Enter));
    let before = app.attach.last_send();
    app.reset_session();
    // Signed in again.
    app.logged_out = false;
    app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
    app.active = 0;
    app.perform(Action::Focus(crate::action::Pane::Composer));
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    type_text(&mut app, "after");
    app.on_event(key(KeyCode::Enter));
    assert_ne!(app.attach.last_send(), before);
    assert_eq!(sent(&mut commands).len(), 2);
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: before,
        reason: "The connection stopped before it was sent".to_owned(),
    });
    assert_eq!(app.composer.text(), "");
    assert!(app.attachments().is_empty());
    assert!(app.sends_out());
}

/// The caption of files is stored as the draft before they are handed to the worker,
/// though it was typed a moment ago: reading and encrypting them may take a while.
/// Before, it was stored only after a pause in typing, so a crash or a kill
/// meanwhile lost it.
#[test]
fn the_caption_of_files_is_stored_before_they_go() {
    let scratch = Scratch::new("app-caption-stored");
    let notes = scratch.file("notes.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    type_text(&mut app, "the caption");
    app.on_event(key(KeyCode::Enter));
    let order: Vec<String> = std::iter::from_fn(|| commands.try_recv().ok())
        .map(|command| command.describe())
        .filter(|seen| seen.starts_with("SaveDraft") || seen.starts_with("SendFiles"))
        .collect();
    assert_eq!(order, ["SaveDraft(!a, 11 bytes)", "SendFiles(!a, 1 files)"]);
}

#[test]
fn files_the_worker_could_not_send_come_back() {
    let scratch = Scratch::new("app-back");
    let notes = scratch.file("notes.txt", b"hello");
    let other = scratch.file("other.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(format!(
        "{}\n{}",
        notes.display(),
        other.display()
    )));
    type_text(&mut app, "the caption");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    assert!(app.attachments().is_empty() && app.composer.is_empty());

    app.on_matrix(MatrixEvent::FilesNotSent {
        send: app.attach.last_send(),
        reason: "notes.txt does not exist".to_owned(),
    });
    assert_eq!(
        toast(&app),
        "notes.txt does not exist. Nothing was sent: the text is back in the composer"
    );
    assert_eq!(paths(&app), [notes.clone(), other.clone()]);
    assert_eq!(app.composer.text(), "the caption");
    // Only once, and never over something written since.
    app.composer.set_text("new words");
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: app.attach.last_send(),
        reason: "again".to_owned(),
    });
    assert_eq!(app.composer.text(), "new words");
    assert_eq!(app.attachments().len(), 2);

    // Reported while another room is open: the files wait where they were.
    app.composer.take();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    app.open_room(1);
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: app.attach.last_send(),
        reason: "no".to_owned(),
    });
    assert!(app.attachments().is_empty() && app.composer.is_empty());
    app.open_room(0);
    assert_eq!(app.attachments().len(), 2);
}

/// A send out from an old room whose new room is joined keeps that room listed until
/// it is answered: a failed send gives its file back to the room's waiting files,
/// which keep it listed too; once a send of them is done, the room leaves the list.
#[test]
fn a_send_out_from_a_replaced_room_keeps_it_listed_until_it_is_done() {
    use crate::matrix::{RoomCategory, RoomSummary};
    use crate::replaced::Lineage;

    let summary = |id: &str, name: &str, lineage: Lineage| RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        category: RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: false,
        call_participants: 0,
        lineage,
    };
    // Beta, joined, continues Alpha.
    let replaced = || {
        MatrixEvent::Rooms(vec![
            summary(
                "!a",
                "Alpha",
                Lineage {
                    tombstoned: true,
                    successor: Some("!b".to_owned()),
                    ..Lineage::default()
                },
            ),
            summary(
                "!b",
                "Beta",
                Lineage {
                    predecessor: Some("!a".to_owned()),
                    ..Lineage::default()
                },
            ),
        ])
    };
    let at = |app: &App, id: &str| app.rooms.iter().position(|room| room.id == id);
    let alpha: Scope = ("!a".to_owned(), None);
    let scratch = Scratch::new("app-replaced-send");
    let photo = scratch.file("photo.png", &[0; 1500]);
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(photo.display().to_string()));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    let send = app.attach.last_send();

    // The replacement comes while it is out, and the new room is opened.
    app.on_matrix(replaced());
    let beta = at(&app, "!b").expect("the new room");
    app.open_room(beta);
    app.on_tick();
    app.on_matrix(replaced());
    assert!(at(&app, "!a").is_some());

    // It fails: the picture is back with the old room, which stays listed.
    app.on_matrix(MatrixEvent::FilesNotSent {
        send,
        reason: "no".to_owned(),
    });
    assert!(at(&app, "!a").is_some());
    assert_eq!(app.attach.files(Some(&alpha)).len(), 1);
    app.on_tick();
    app.on_matrix(replaced());
    assert!(at(&app, "!a").is_some());

    // Sent again from there, the new room opened: listed until it is done.
    let alpha_at = at(&app, "!a").unwrap();
    app.open_room(alpha_at);
    app.focus = Pane::Composer;
    assert_eq!(paths(&app), std::slice::from_ref(&photo));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    let again = app.attach.last_send();
    let beta = at(&app, "!b").unwrap();
    app.open_room(beta);
    app.on_tick();
    assert!(at(&app, "!a").is_some());
    app.on_matrix(MatrixEvent::FilesSent(again));
    assert!(at(&app, "!a").is_none());
    assert!(app.is_left_out("!a"));
}

#[test]
fn each_answer_gives_back_the_files_of_its_own_send() {
    let scratch = Scratch::new("app-two-sends");
    let first = scratch.file("first.txt", b"hello");
    let second = scratch.file("second.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(first.display().to_string()));
    app.on_event(key(KeyCode::Enter));
    let first_send = app.attach.last_send();
    app.open_room(1);
    app.focus = Pane::Composer;
    app.on_event(InputEvent::Paste(second.display().to_string()));
    app.on_event(key(KeyCode::Enter));
    let second_send = app.attach.last_send();
    assert_ne!(first_send, second_send);
    assert_eq!(sent(&mut commands).len(), 2);

    // The second is done, then the first fails: the first's file comes back, to
    // the room it was sent in, and the second's does not.
    app.on_matrix(MatrixEvent::FilesSent(second_send));
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: first_send,
        reason: "no".to_owned(),
    });
    assert!(app.attachments().is_empty());
    app.open_room(0);
    assert_eq!(paths(&app), std::slice::from_ref(&first));

    // An answer for a send that is not out (answered twice) changes nothing.
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: second_send,
        reason: "late".to_owned(),
    });
    assert_eq!(paths(&app), std::slice::from_ref(&first));
    app.open_room(1);
    assert!(app.attachments().is_empty());
}

/// Pastes `names`, each made in `scratch`, and sends them with `caption`. The number of
/// the send.
fn send_files(app: &mut App, scratch: &Scratch, names: &[&str], caption: &str) -> u64 {
    let pasted: Vec<String> = names
        .iter()
        .map(|name| scratch.file(name, b"hello").display().to_string())
        .collect();
    app.on_event(InputEvent::Paste(pasted.join("\n")));
    type_text(app, caption);
    app.on_event(key(KeyCode::Enter));
    app.attach.last_send()
}

/// The worker's word on the file at `at` of `send`: refused, or in the send queue.
fn told_of(app: &mut App, send: u64, at: usize, refused: Option<&str>) {
    app.on_matrix(MatrixEvent::FileOfSend {
        send,
        at,
        result: match refused {
            None => Ok(number(send, at)),
            Some(reason) => Err(reason.to_owned()),
        },
    });
}

/// What the file at `at` of `send` is in the timeline once it is in the send queue.
fn number(send: u64, at: usize) -> ItemRef {
    ItemRef::Transaction(format!("{send}-{at}"))
}

/// The conversation has the messages it had, and `ours`: each with its number and its text.
fn now_has(app: &mut App, ours: &[(ItemRef, &str)]) {
    let ours = ours.iter().map(|(item, body)| Message {
        id: format!("{body} is here"),
        item: Some(item.clone()),
        body: (*body).to_owned(),
        own: true,
        state: crate::model::SendState::Sending,
        ..Message::default()
    });
    let mut messages = vec![remote("one", "first"), remote("two", "second")];
    messages.extend(ours);
    app.on_matrix(MatrixEvent::Timeline {
        room_id: app.room_id().unwrap(),
        generation: app.generation,
        messages,
        reached_start: true,
        detached: None,
    });
}

/// Time passes, and the app has its beat.
fn passes(app: &mut App, clock: &GivenClock, millis: u64) {
    clock.pass(std::time::Duration::from_millis(millis));
    app.on_tick();
}

/// The texts of the messages behind the first two.
fn behind(app: &App) -> Vec<&str> {
    let messages = app.messages().iter().skip(2);
    messages.map(|message| message.body.as_str()).collect()
}

fn names(app: &App) -> Vec<&str> {
    let files = app.attachments().iter();
    files.map(|file| file.name.as_str()).collect()
}

/// The texts sent so far, each with its room; anything else sent is forgotten.
fn texts(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(String, String)> {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::Send {
                room_id,
                message: Outgoing::Text { plain, .. },
                ..
            } => Some((room_id, plain)),
            _ => None,
        })
        .collect()
}

/// The stand-ins of the open conversation: what each says of its file, and its label.
fn stand_ins(app: &App) -> Vec<(String, String)> {
    app.messages()
        .iter()
        .filter(|message| message.local.is_some())
        .map(|message| (message.body.clone(), message.sending_label()))
        .collect()
}

/// A file of several that is refused comes back into the composer, with the reason, and
/// what was begun there is as it was. Enter in that moment sends what was written alone,
/// not as the file's caption.
#[test]
fn a_refused_file_of_several_comes_back_beside_what_was_begun() {
    let scratch = Scratch::new("app-refused-one");
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt", "3.txt"], "caption");
    assert_eq!(sent(&mut commands).len(), 1);
    type_text(&mut app, "something new");
    told_of(&mut app, send, 0, None);
    assert!(names(&app).is_empty());
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    assert_eq!(names(&app), ["2.txt"]);
    assert_eq!(
        toast(&app),
        "2.txt does not exist. It is back in the composer"
    );
    assert_eq!(app.composer.text(), "something new");
    type_text(&mut app, "!");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(
        texts(&mut commands),
        [("!a".to_owned(), "something new!".to_owned())]
    );
    assert_eq!(names(&app), ["2.txt"]);
    assert!(app.composer.is_empty());
    // The rest went, and the file still waits.
    told_of(&mut app, send, 2, None);
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert_eq!(names(&app), ["2.txt"]);
    // Once the user has seen it, it goes as any other does.
    app.after_a_pause();
    type_text(&mut app, "again");
    app.on_event(key(KeyCode::Enter));
    let again = sent(&mut commands);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].1, [scratch.0.join("2.txt")]);
    assert!(again[0].2.is_some());
    assert!(names(&app).is_empty());
}

/// More than one refused: all of them are back, in their order, and one line names the
/// first and counts them. On a phone it says so with the reason, however long the name.
#[test]
fn several_refused_files_come_back_with_one_line_for_all() {
    let scratch = Scratch::new("app-refused-more");
    let (mut app, mut commands) = connected();
    let send = send_files(
        &mut app,
        &scratch,
        &["1.txt", "2.txt", "3.txt", "4.txt"],
        "",
    );
    assert_eq!(sent(&mut commands).len(), 1);
    let long = format!("{}.mp4", "holiday-at-the-sea-".repeat(8));
    let reason = upload::too_large(&long, 250_000_000, Some(100_000_000)).unwrap();
    told_of(&mut app, send, 0, None);
    told_of(&mut app, send, 1, Some(&reason));
    // What the last two lines say, where a toast is.
    let said = |app: &mut App, width, height| {
        let shown = screen(app, width, height).replace('"', " ");
        let lines: Vec<&str> = shown.lines().collect();
        let last = lines[lines.len() - 2..].join(" ");
        last.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let phone = said(&mut app, 41, 20);
    assert!(phone.contains("holiday-at-the-sea-"), "{phone}");
    assert!(phone.contains("is too large: 250 MB"), "{phone}");
    told_of(&mut app, send, 2, None);
    told_of(&mut app, send, 3, Some("4.txt does not exist"));
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert_eq!(names(&app), ["2.txt", "4.txt"]);
    assert_eq!(toast(&app), format!("2 files came back. {reason}"));
    let phone = said(&mut app, 41, 20);
    assert!(phone.contains("2 files came back"), "{phone}");
    assert!(phone.contains("holiday-at-the-sea-"), "{phone}");
    assert!(phone.contains("is too large: 250 MB"), "{phone}");
    let terminal = said(&mut app, 80, 24);
    assert!(terminal.ends_with(&reason), "{terminal}");
}

/// New files with a caption of their own are being got ready as a refused one comes back:
/// it stands behind them, and Enter waits until the user has seen it.
#[test]
fn a_refused_file_stands_behind_the_files_attached_since() {
    let scratch = Scratch::new("app-refused-behind");
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
    let new = scratch.file("new.txt", b"new");
    app.on_event(InputEvent::Paste(new.display().to_string()));
    type_text(&mut app, "of the new one");
    assert_eq!(sent(&mut commands).len(), 1);
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    assert_eq!(names(&app), ["new.txt", "2.txt"]);
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    assert_eq!(toast(&app), "Press Enter again to send the files");
    // Another key sends.
    let composer = crate::keymap::Context::Composer;
    app.keymap
        .apply_rebind(composer, Action::Send, KeyCode::F(5), KeyModifiers::NONE);
    app.on_event(key(KeyCode::F(5)));
    assert!(sent(&mut commands).is_empty());
    assert_eq!(toast(&app), "Press F5 again to send the files");
    app.keymap.unbind_action(composer, Action::Send).unwrap();
    app.perform(Action::Send);
    assert!(sent(&mut commands).is_empty());
    assert_eq!(toast(&app), "Once more to send the files");
    app.keymap
        .apply_rebind(composer, Action::Send, KeyCode::Enter, KeyModifiers::NONE);
    app.set_key_bar(true);
    app.on_event(key(KeyCode::Enter));
    assert!(sent(&mut commands).is_empty());
    assert_eq!(toast(&app), "Tap ➤ again to send the files");
    app.set_key_bar(false);
    assert_eq!(names(&app), ["new.txt", "2.txt"]);
    assert_eq!(app.composer.text(), "of the new one");
    app.after_a_pause();
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
}

/// Ctrl-C in the moment a file comes back clears what the user has attached and written,
/// not the file, which they have not seen yet. The next one takes it, too.
#[test]
fn clearing_the_draft_leaves_a_file_that_has_just_come_back() {
    let scratch = Scratch::new("app-refused-clear");
    let (mut app, _commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
    let new = scratch.file("new.txt", b"new");
    app.on_event(InputEvent::Paste(new.display().to_string()));
    type_text(&mut app, "of the new one");
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    assert_eq!(names(&app), ["new.txt", "2.txt"]);
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    assert_eq!(names(&app), ["2.txt"]);
    assert!(app.composer.is_empty());
    app.after_a_pause();
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    )));
    assert!(names(&app).is_empty());
}

/// Backspace held down to delete a text goes on when that is gone, and takes off files
/// from the last one: not one that came back meanwhile.
#[test]
fn a_held_backspace_does_not_take_off_a_file_that_has_just_come_back() {
    let scratch = Scratch::new("app-refused-backspace");
    let (mut app, _commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
    let new = scratch.file("new.txt", b"new");
    app.on_event(InputEvent::Paste(new.display().to_string()));
    type_text(&mut app, "ab");
    app.on_event(key(KeyCode::Backspace));
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    app.on_event(key(KeyCode::Backspace));
    assert!(app.composer.is_empty());
    assert_eq!(names(&app), ["new.txt", "2.txt"]);
    app.on_event(key(KeyCode::Backspace));
    assert_eq!(names(&app), ["2.txt"]);
    app.on_event(key(KeyCode::Backspace));
    assert_eq!(names(&app), ["2.txt"]);
    app.after_a_pause();
    app.on_event(key(KeyCode::Backspace));
    assert!(names(&app).is_empty());
}

/// The user went on in another room: the file is back where it was sent from, and what
/// is open stays as it is.
#[test]
fn a_refused_file_comes_back_where_it_was_sent_from() {
    let scratch = Scratch::new("app-refused-elsewhere");
    let (mut app, _commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
    app.open_room(1);
    type_text(&mut app, "to Beta");
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert!(names(&app).is_empty());
    assert_eq!(app.composer.text(), "to Beta");
    assert_eq!(
        toast(&app),
        "2.txt does not exist. It is back in its conversation"
    );
    app.open_room(0);
    assert_eq!(names(&app), ["2.txt"]);
    // Its room is gone by the time the next is refused: told, and nothing else.
    let send = send_files(&mut app, &scratch, &["3.txt", "4.txt"], "");
    app.rooms.remove(0);
    app.active = 0;
    told_of(&mut app, send, 1, Some("4.txt does not exist"));
    assert_eq!(toast(&app), "4.txt does not exist. It was not sent");
    assert!(names(&app).is_empty());
}

/// The connection crashes after a file was refused: only what the worker had not told of
/// comes back with the restart, and what the user took off stays away.
#[test]
fn a_restart_gives_back_only_the_files_not_told_of() {
    let scratch = Scratch::new("app-refused-restart");
    let (mut app, _commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt", "3.txt"], "");
    told_of(&mut app, send, 0, None);
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    app.remove_attachment(0);
    assert!(app.return_handed_files_on_restart());
    assert_eq!(names(&app), ["3.txt"]);
}

/// An app that a worker's crash is a crash for, as [`connected`] otherwise.
fn signed_in() -> (App, UnboundedReceiver<MatrixCmd>) {
    let (mut app, commands) = connected();
    app.is_demo = false;
    app.user_id = Some("@me:example.org".into());
    (app, commands)
}

/// The next worker, after a crash: it is logged in. What the app asks of it.
fn next_worker(app: &mut App) -> UnboundedReceiver<MatrixCmd> {
    let (handle, commands) = MatrixHandle::for_test();
    app.attach_worker(handle);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    commands
}

/// The rooms of [`connected`], as a worker lists them.
fn listed() -> MatrixEvent {
    let room = |id: &str, name: &str| crate::matrix::RoomSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        category: crate::matrix::RoomCategory::Room,
        notifications: 0,
        preview: None,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        encrypted: false,
        call_participants: 0,
        lineage: crate::replaced::Lineage::default(),
    };
    MatrixEvent::Rooms(vec![room("!a", "Alpha"), room("!b", "Beta")])
}

/// A file in Alpha that was noted as waiting, as the next start finds it.
fn cut(name: &str) -> crate::matrix::Interrupted {
    crate::matrix::Interrupted {
        room_id: "!a".into(),
        name: name.into(),
        size: 5,
        waiting: true,
        maybe_sent: false,
    }
}

/// The caption is in the send queue with the first file: no draft any more, while the
/// others are being read. The store does not keep it, and a crash does not bring it back.
#[test]
fn a_caption_that_went_with_the_first_file_does_not_come_back() {
    let scratch = Scratch::new("app-caption-went");
    let (mut app, mut commands) = signed_in();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "the caption");
    let stored = |commands: &mut UnboundedReceiver<MatrixCmd>| -> Vec<String> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::SaveDraft { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    };
    assert_eq!(stored(&mut commands), ["the caption"]);
    type_text(&mut app, "something new");
    let _ = stored(&mut commands);
    told_of(&mut app, send, 0, None);
    assert_eq!(stored(&mut commands), ["something new"]);
    app.on_worker_crashed(true);
    assert_eq!(names(&app), ["2.txt"]);
    assert_eq!(app.composer.text(), "something new");
    let mut commands = next_worker(&mut app);
    app.on_matrix(listed());
    let kept = stored(&mut commands);
    assert!(
        !kept.iter().any(|text| text.contains("the caption")),
        "{kept:?}"
    );
}

/// What a restart gave back is known until the start after it, which had nothing to tell.
/// A file that is lost later is told of, though it is the same one by its room, name and
/// size.
#[test]
fn what_a_restart_gave_back_hides_no_later_loss() {
    let scratch = Scratch::new("app-given-back-once");
    let (mut app, _commands) = signed_in();
    for n in 1..=5 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    app.on_worker_crashed(true);
    assert_eq!(names(&app).len(), 5);
    // Its notes had not reached the store: there is nothing to tell of.
    let _commands = next_worker(&mut app);
    app.on_matrix(listed());
    app.on_matrix(MatrixEvent::SessionRestarting);
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@me:example.org".into(),
    });
    app.on_matrix(MatrixEvent::BigUploadsInterrupted {
        uploads: vec![cut("5.txt")],
        more: 1,
    });
    let told = toast(&app);
    assert!(told.starts_with("2 files were not sent"), "{told}");
    assert!(told.contains("5.txt (5 B)"), "{told}");
}

/// The worker keeps the notes of so many files, and counts the others: one that is back in
/// the composer and is not among those noted is one of the others.
#[test]
fn a_file_that_is_back_and_was_only_counted_is_counted_no_more() {
    let scratch = Scratch::new("app-given-back-counted");
    let (mut app, _commands) = signed_in();
    for n in 1..=5 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    app.on_worker_crashed(true);
    let _commands = next_worker(&mut app);
    app.on_matrix(MatrixEvent::BigUploadsInterrupted {
        uploads: vec![cut("other.txt")],
        more: 3,
    });
    let told = toast(&app);
    assert!(told.starts_with("3 files were not sent"), "{told}");
}

/// The rescue gives everything back at once. Of what was being written at that moment nobody
/// knows whether it went, and the user hears it then, too, once.
#[test]
fn what_may_have_gone_as_the_worker_crashed_is_not_called_unsent() {
    let scratch = Scratch::new("app-crash-unsure");
    let words = "It is not known whether your last message was sent";
    for (with_file, restarts) in [(true, true), (true, false), (false, true), (false, false)] {
        let (mut app, mut commands) = signed_in();
        let unsure = if with_file {
            let send = send_files(&mut app, &scratch, &["1.txt"], "the caption");
            MatrixEvent::FilesUnsure { send, from: 0 }
        } else {
            type_text(&mut app, "the caption");
            app.on_event(key(KeyCode::Enter));
            let mut asked = std::iter::from_fn(|| commands.try_recv().ok());
            let send = asked.find_map(|command| match command {
                MatrixCmd::Send { send, .. } => Some(send),
                _ => None,
            });
            MatrixEvent::TextUnsure(send.unwrap())
        };
        app.on_matrix(MatrixEvent::WorkerCrashing);
        app.on_matrix(unsure);
        app.on_worker_crashed(restarts);
        assert!(toast(&app).contains(words), "{}", toast(&app));
        assert_eq!(app.composer.text(), "the caption");
        assert_eq!(names(&app).len(), usize::from(with_file));
        app.on_worker_crashed(restarts);
        let said = app.toast.as_ref().map(|(said, _)| said.clone());
        assert!(!said.unwrap_or_default().contains(words));
    }
}

/// The worker crashes in the moment in which a file that had waited went, and its note is
/// being taken from the store. The file went: it is not back, and the next start, which
/// may find the note, does not tell of it as lost.
#[test]
fn a_file_that_went_as_the_worker_crashed_is_not_told_as_lost() {
    let scratch = Scratch::new("app-went-in-crash");
    for last in [false, true] {
        let (mut app, _commands) = signed_in();
        let first = send_files(&mut app, &scratch, &["1.txt"], "");
        for n in 2..=4 {
            send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
        }
        let files = ["5a.txt", "5b.txt", "5c.txt"];
        let fifth = send_files(&mut app, &scratch, &files, "the fifth");
        app.on_matrix(MatrixEvent::FilesSent(first));
        told_of(&mut app, fifth, 0, None);
        // What the send owed as it was stopped.
        app.on_matrix(MatrixEvent::WorkerCrashing);
        if last {
            told_of(&mut app, fifth, 1, None);
            app.on_matrix(MatrixEvent::FilesSent(fifth));
        } else {
            app.on_matrix(MatrixEvent::FilesPartlySent {
                send: fifth,
                from: 2,
                reason: "stopped".to_owned(),
            });
        }
        app.on_worker_crashed(true);
        let (back, found) = if last {
            (vec!["2.txt", "3.txt", "4.txt"], vec![cut("5c.txt")])
        } else {
            let back = vec!["2.txt", "3.txt", "4.txt", "5c.txt"];
            (back, vec![cut("5b.txt"), cut("5c.txt")])
        };
        assert_eq!(names(&app), back);
        assert_eq!(app.composer.text(), "");
        let _commands = next_worker(&mut app);
        app.toast = None;
        app.on_matrix(MatrixEvent::BigUploadsInterrupted {
            uploads: found,
            more: 0,
        });
        assert_eq!(toast(&app), "");
    }
}

/// The user has just taken out a file as the worker crashes. It does not come back with the
/// others, and the next session, which may find it noted all the same, does not tell of it as
/// lost.
#[test]
fn a_file_that_is_out_as_the_worker_crashes_is_not_told_as_lost() {
    let scratch = Scratch::new("app-out-in-crash");
    let (mut app, _commands) = signed_in();
    for n in 1..=4 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    let send = send_files(&mut app, &scratch, &["5a.txt", "5b.txt"], "the fifth");
    app.on_matrix(MatrixEvent::WorkerCrashing);
    let taken = true;
    app.on_matrix(MatrixEvent::FileTakenOut { send, at: 1, taken });
    app.on_worker_crashed(true);
    assert_eq!(names(&app), ["1.txt", "2.txt", "3.txt", "4.txt", "5a.txt"]);
    assert_eq!(app.composer.text(), "the fifth");
    let _commands = next_worker(&mut app);
    app.toast = None;
    app.on_matrix(MatrixEvent::BigUploadsInterrupted {
        uploads: vec![cut("5a.txt"), cut("5b.txt")],
        more: 0,
    });
    assert_eq!(toast(&app), "");
}

/// A word on a file that the send does not have changes nothing: it is not counted among
/// those refused.
#[test]
fn a_word_on_a_file_that_a_send_does_not_have_is_not_counted() {
    let scratch = Scratch::new("app-refused-no-file");
    let (mut app, _commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
    told_of(&mut app, send, 7, Some("7.txt does not exist"));
    assert!(names(&app).is_empty());
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    assert_eq!(names(&app), ["2.txt"]);
    assert_eq!(
        toast(&app),
        "2.txt does not exist. It is back in the composer"
    );
}

/// The worker gets a send at once also while it reads as many files as it can: what is
/// written after it must not overtake it. The files of such a one are noted as on their way
/// before the worker hears of the send.
#[test]
fn a_fifth_send_is_handed_over_at_once_and_noted() {
    let scratch = Scratch::new("app-fifth-send");
    let (mut app, mut commands) = connected();
    for n in 1..=4 {
        send_files(&mut app, &scratch, &[&format!("clip-{n}.bin")], "");
    }
    assert_eq!(sent(&mut commands).len(), 4);
    let fifth = send_files(&mut app, &scratch, &["one.txt", "two.txt"], "both");
    type_text(&mut app, "after it");
    app.on_event(key(KeyCode::Enter));
    let order: Vec<&str> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::BigUpload(crate::matrix::BigUploadCmd::Waiting { files, .. }) => {
                assert_eq!(files.len(), 2);
                Some("noted")
            }
            MatrixCmd::SendFiles {
                send,
                caption,
                noted,
                ..
            } => {
                assert_eq!((send, noted.len()), (fifth, 2));
                assert!(caption.is_some());
                Some("files")
            }
            MatrixCmd::Send { .. } => Some("text"),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["noted", "files", "text"]);
    assert!(app.composer.is_empty() && names(&app).is_empty());
    app.on_matrix(MatrixEvent::FilesSent(fifth));
    assert!(sent(&mut commands).is_empty());
}

/// A small picture is in the chat before anybody misses it. What takes longer than a second
/// is shown, from the first send on: each file until the conversation has the message itself,
/// so that it is there once at every moment. A refused one goes back to the composer.
#[test]
fn a_file_is_shown_as_on_its_way_once_that_takes_longer_than_a_second() {
    let scratch = Scratch::new("app-long-files");
    let clock = GivenClock::start();
    let (mut app, _commands) = connected();
    let files = ["one.txt", "two.txt", "three.txt"];
    let send = send_files(&mut app, &scratch, &files, "all of them");
    for millis in [0, 500, 400] {
        passes(&mut app, &clock, millis);
        assert!(behind(&app).is_empty());
    }
    assert!(!screen(&mut app, 80, 24).contains("◌ sending"));
    passes(&mut app, &clock, 200);
    let shown = [
        "📎 one.txt · 5 B\nall of them",
        "📎 two.txt · 5 B",
        "📎 three.txt · 5 B",
    ];
    assert_eq!(behind(&app), shown);
    assert!(
        stand_ins(&app)
            .iter()
            .all(|(_, label)| label == "◌ sending")
    );
    let on_screen = screen(&mut app, 80, 24);
    assert!(on_screen.contains("◌ sending"), "{on_screen}");
    // It stays there until the conversation has the message, and the selection goes on to that.
    app.timeline.selected = Some(2);
    told_of(&mut app, send, 0, None);
    assert_eq!(behind(&app), shown);
    now_has(&mut app, &[]);
    assert_eq!(behind(&app), shown);
    let one = (number(send, 0), "one.txt");
    now_has(&mut app, std::slice::from_ref(&one));
    assert_eq!(behind(&app), ["one.txt", shown[1], shown[2]]);
    assert_eq!(app.timeline.selected, Some(2));
    // The list may be first.
    now_has(&mut app, &[one.clone(), (number(send, 1), "two.txt")]);
    told_of(&mut app, send, 1, None);
    assert_eq!(behind(&app), ["one.txt", "two.txt", shown[2]]);
    told_of(&mut app, send, 2, Some("three.txt does not exist"));
    assert_eq!(behind(&app), ["one.txt", "two.txt"]);
    assert_eq!(names(&app), ["three.txt"]);
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert_eq!(behind(&app), ["one.txt", "two.txt"]);
    assert!(!app.big_uploads.shows_deferred());
}

/// Nothing flickers: what is in the send queue within the second never has a stand-in, also
/// while others of the same send are still read.
#[test]
fn a_file_that_goes_within_a_second_has_no_stand_in() {
    let scratch = Scratch::new("app-quick-files");
    let clock = GivenClock::start();
    let (mut app, _commands) = connected();
    let quick = send_files(&mut app, &scratch, &["quick.txt"], "");
    let send = send_files(&mut app, &scratch, &["one.txt", "two.txt"], "");
    passes(&mut app, &clock, 900);
    told_of(&mut app, quick, 0, None);
    app.on_matrix(MatrixEvent::FilesSent(quick));
    told_of(&mut app, send, 0, None);
    passes(&mut app, &clock, 200);
    assert_eq!(behind(&app), ["📎 two.txt · 5 B"]);
    // Nobody would hear of what is in a send any more.
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert!(behind(&app).is_empty());
}

/// The whole send is answered right behind its last file, before the conversation has the
/// message: the stand-in waits for that all the same, but not for ever.
#[test]
fn the_last_stand_in_of_a_send_stays_until_the_message_is_there() {
    let scratch = Scratch::new("app-last-stand-in");
    let clock = GivenClock::start();
    let (mut app, _commands) = connected();
    for comes in [true, false] {
        let send = send_files(&mut app, &scratch, &["one.txt"], "");
        passes(&mut app, &clock, 1_100);
        told_of(&mut app, send, 0, None);
        app.on_matrix(MatrixEvent::FilesSent(send));
        passes(&mut app, &clock, 250);
        assert_eq!(behind(&app), ["📎 one.txt · 5 B"]);
        if comes {
            now_has(&mut app, &[(number(send, 0), "one.txt")]);
            assert_eq!(behind(&app), ["one.txt"]);
            now_has(&mut app, &[]);
        } else {
            passes(&mut app, &clock, 2_000);
        }
        assert!(behind(&app).is_empty());
    }
}

/// The server has the message before the conversation shows it, and that shows it by what the
/// server calls it. The app hears of that before the message is there or after it, and before
/// the message is said to be in the send queue or after it. No other message takes the place of
/// a stand-in: neither older ones of ours that are loaded meanwhile, nor what we write after it.
#[test]
fn a_message_that_is_sent_already_takes_its_stand_ins_place() {
    let scratch = Scratch::new("app-sent-already");
    let clock = GivenClock::start();
    let (mut app, _commands) = connected();
    let send = send_files(&mut app, &scratch, &["one.txt", "two.txt"], "");
    passes(&mut app, &clock, 1_100);
    told_of(&mut app, send, 0, None);
    told_of(&mut app, send, 1, None);
    let shown = ["📎 one.txt · 5 B", "📎 two.txt · 5 B"];
    let ours = |n: u64, body: &str| Message {
        own: true,
        ..remote(&format!("ours {n}"), body)
    };
    let list = |app: &mut App, older: &[Message], newer: &[Message]| {
        let mut messages = older.to_vec();
        messages.extend([remote("one", "first"), remote("two", "second")]);
        messages.extend_from_slice(newer);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: app.room_id().unwrap(),
            generation: app.generation,
            messages,
            reached_start: true,
            detached: None,
        });
    };
    let older = [ours(1, "one.txt"), ours(2, "two.txt")];
    list(&mut app, &older, &[]);
    let text = ours(3, "a text");
    list(&mut app, &older, std::slice::from_ref(&text));
    let all = ["one.txt", "two.txt", "first", "second", "a text"];
    let bodies = |app: &App| -> Vec<String> {
        let messages = app.messages().iter();
        messages.map(|message| message.body.clone()).collect()
    };
    assert_eq!(bodies(&app), [&all[..], &shown[..]].concat());
    // The second is there, and then the app hears that it is that one.
    let its_number = |at: usize| format!("{send}-{at}");
    let went = |app: &mut App, number: String, event_id: &str| {
        let event_id = event_id.to_owned();
        app.on_matrix(MatrixEvent::MessageWent { number, event_id });
    };
    let newer = [text, ours(4, "two.txt")];
    list(&mut app, &older, &newer);
    assert_eq!(bodies(&app).len(), 8);
    let found = (its_number(1), "$ours 4".to_owned());
    app.on_matrix(MatrixEvent::MessagesFound(vec![found]));
    let there = [&all[..], &["two.txt", shown[0]]].concat();
    assert_eq!(bodies(&app), there);
    // The first went, and is there a moment later.
    went(&mut app, its_number(0), "$ours 5");
    assert_eq!(bodies(&app), there);
    let newer = [&newer[..], &[ours(5, "one.txt")]].concat();
    list(&mut app, &older, &newer);
    let there = [&all[..], &["two.txt", "one.txt"]].concat();
    assert_eq!(bodies(&app), there);
    // This one went before the app heard that it was in the send queue.
    let send = send_files(&mut app, &scratch, &["one.txt"], "");
    app.a_second_passes();
    let newer = [&newer[..], &[ours(6, "one.txt")]].concat();
    went(&mut app, format!("{send}-0"), "$ours 6");
    list(&mut app, &older, &newer);
    assert_eq!(bodies(&app).len(), 9);
    told_of(&mut app, send, 0, None);
    assert_eq!(bodies(&app), [&there[..], &["one.txt"]].concat());
}

/// What is written after a file is in the conversation after it, as it goes out.
#[test]
fn a_text_written_after_a_file_stands_below_it() {
    let scratch = Scratch::new("app-text-below");
    let clock = GivenClock::start();
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["one.txt"], "");
    type_text(&mut app, "after it");
    app.on_event(key(KeyCode::Enter));
    let order: Vec<&str> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::SendFiles { .. } => Some("file"),
            MatrixCmd::Send { .. } => Some("text"),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["file", "text"]);
    passes(&mut app, &clock, 1_100);
    assert_eq!(behind(&app), ["📎 one.txt · 5 B"]);
    told_of(&mut app, send, 0, None);
    let text = (ItemRef::Transaction("text".to_owned()), "after it");
    now_has(&mut app, &[(number(send, 0), "one.txt"), text]);
    assert_eq!(behind(&app), ["one.txt", "after it"]);
}

/// The second goes on while another conversation is open, and what is on its way is shown
/// only where it goes.
#[test]
fn a_file_on_its_way_is_shown_in_its_own_conversation() {
    let scratch = Scratch::new("app-other-room");
    let clock = GivenClock::start();
    let (mut app, mut commands) = connected();
    let of_room = send_files(&mut app, &scratch, &["room.txt"], "");
    app.open_thread(0);
    let of_thread = send_files(&mut app, &scratch, &["thread.txt"], "");
    assert_eq!(sent(&mut commands).len(), 2);
    app.close_thread();
    app.open_room(1);
    passes(&mut app, &clock, 1_100);
    assert!(stand_ins(&app).is_empty());
    app.open_room(0);
    let shown =
        |app: &App| -> Vec<String> { stand_ins(app).into_iter().map(|(body, _)| body).collect() };
    assert_eq!(shown(&app), ["📎 room.txt · 5 B"]);
    app.open_thread(0);
    assert_eq!(shown(&app), ["📎 thread.txt · 5 B"]);
    // Each goes where it is open or not.
    told_of(&mut app, of_room, 0, Some("room.txt does not exist"));
    assert_eq!(shown(&app), ["📎 thread.txt · 5 B"]);
    told_of(&mut app, of_thread, 0, Some("thread.txt does not exist"));
    assert!(shown(&app).is_empty());
    app.close_thread();
    assert!(shown(&app).is_empty());
}

/// A file can be taken back from the first send on, until the worker writes it into the send
/// queue.
#[test]
fn a_file_of_the_first_send_is_taken_back() {
    let scratch = Scratch::new("app-first-taken-back");
    for taken in [true, false] {
        let clock = GivenClock::start();
        let (mut app, mut commands) = connected();
        let send = send_files(&mut app, &scratch, &["one.txt"], "a caption");
        passes(&mut app, &clock, 1_100);
        assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 0)]);
        app.on_matrix(MatrixEvent::FileTakenOut { send, at: 0, taken });
        let (said, caption) = if taken {
            let said = "one.txt: upload cancelled, nothing was sent: \
                        the text is back in the composer";
            (said, "a caption")
        } else {
            (TOO_LATE_TO_TAKE_OUT, "")
        };
        assert_eq!(toast(&app), said);
        assert_eq!(app.composer.text(), caption);
        assert_eq!(behind(&app).len(), usize::from(!taken));
        assert_eq!(app.attach.handed.contains_key(&send), !taken);
    }
}

/// The user presses Del on the only file of a message as the worker has just written it into
/// the send queue. The word on that, and the one that all is sent, come first. The user hears
/// all the same that it goes, on a phone, too.
#[test]
fn a_file_that_went_as_it_was_taken_back_is_told_of() {
    let scratch = Scratch::new("app-just-went");
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["one.txt"], "a caption");
    app.a_second_passes();
    assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 0)]);
    told_of(&mut app, send, 0, None);
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert_eq!(toast(&app), TOO_LATE_TO_TAKE_OUT);
    let shown = screen(&mut app, 41, 20).replace('"', " ");
    let lines: Vec<&str> = shown.lines().collect();
    let last = lines[lines.len() - 2..].join(" ");
    let last = last.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(last.contains(TOO_LATE_TO_TAKE_OUT), "{last}");
    // It is told once, though the worker answers Del as well: not after the next Del, which
    // cancels the message.
    app.toast = None;
    assert_eq!(deletes(&mut app, &mut commands, 0), []);
    assert!(behind(&app).is_empty());
    let taken = false;
    app.on_matrix(MatrixEvent::FileTakenOut { send, at: 0, taken });
    assert!(app.toast.is_none());
}

/// The connection is just made anew: what the worker is asked to do would be lost. So nothing
/// goes from the chat as if it were cancelled, and the user hears why.
#[test]
fn no_file_is_cancelled_while_the_worker_is_away() {
    let scratch = Scratch::new("app-cancel-away");
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["one.txt", "two.txt"], "");
    app.a_second_passes();
    told_of(&mut app, send, 0, None);
    let shown: Vec<String> = behind(&app).into_iter().map(str::to_owned).collect();
    app.session_restarting = true;
    for at in 0..2 {
        app.toast = None;
        while commands.try_recv().is_ok() {}
        assert_eq!(deletes(&mut app, &mut commands, at), []);
        let said = "Not connected; cannot cancel the upload right now";
        assert_eq!(toast(&app), said);
        assert_eq!(behind(&app), shown);
    }
    app.session_restarting = false;
    assert_eq!(deletes(&mut app, &mut commands, 1), [(send, 1)]);
}

/// Del is pressed on a file, and the room is gone from the list and there again before the
/// worker answers: that is no news of a file that anybody sees.
#[test]
fn nothing_is_said_of_a_file_whose_room_went_meanwhile() {
    let scratch = Scratch::new("app-room-went");
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["one.txt"], "");
    app.a_second_passes();
    assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 0)]);
    app.forget_big_uploads("!a");
    app.toast = None;
    let taken = false;
    app.on_matrix(MatrixEvent::FileTakenOut { send, at: 0, taken });
    assert!(app.toast.is_none());
}

/// In the send queue it is a message on its way, though the chat has not got that yet: Del
/// cancels it as one, and the caption, which went with it, is not shown with the next.
#[test]
fn a_file_that_just_went_is_cancelled_as_a_message() {
    let scratch = Scratch::new("app-went-cancelled");
    let (mut app, mut commands) = connected();
    let files = ["one.txt", "two.txt"];
    let send = send_files(&mut app, &scratch, &files, "both");
    app.a_second_passes();
    told_of(&mut app, send, 0, None);
    assert_eq!(behind(&app), ["📎 one.txt · 5 B\nboth", "📎 two.txt · 5 B"]);
    while commands.try_recv().is_ok() {}
    app.timeline.selected = Some(app.messages().len() - 2);
    app.perform(Action::Focus(Pane::Timeline));
    app.perform(Action::Delete);
    let asked: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
    let is_it = |command: &MatrixCmd| {
        matches!(command, MatrixCmd::Redact { room_id, item, .. }
            if room_id == "!a" && *item == number(send, 0))
    };
    assert!(asked.iter().any(is_it));
    let asks_the_worker = |command: &MatrixCmd| matches!(command, MatrixCmd::TakeFileOut { .. });
    assert!(!asked.iter().any(asks_the_worker));
    assert_eq!(behind(&app), ["📎 two.txt · 5 B"]);
    assert!(app.composer.is_empty() && app.toast.is_none());
    // The other goes on.
    assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 1)]);
}

/// The user presses Del, and the file comes back into the composer by itself in the same
/// moment: that is what the user hears, and no more.
#[test]
fn a_file_that_comes_back_as_it_is_taken_out_is_told_of_once() {
    let scratch = Scratch::new("app-back-as-taken");
    for whole in [true, false] {
        let (mut app, mut commands) = connected();
        let files = ["one.txt", "two.txt"];
        let send = send_files(&mut app, &scratch, &files, "both");
        app.a_second_passes();
        let at = usize::from(!whole);
        assert_eq!(deletes(&mut app, &mut commands, at), [(send, at)]);
        let reason = "it does not exist";
        if whole {
            app.on_matrix(MatrixEvent::FilesNotSent {
                send,
                reason: reason.to_owned(),
            });
        } else {
            told_of(&mut app, send, 0, None);
            told_of(&mut app, send, 1, Some(reason));
        }
        let said = toast(&app).to_owned();
        assert!(said.contains(reason), "{said}");
        let taken = false;
        app.on_matrix(MatrixEvent::FileTakenOut { send, at, taken });
        assert_eq!(toast(&app), said);
    }
}

/// Del on the stand-in at `at` of those shown: what the worker is asked to take out.
fn deletes(
    app: &mut App,
    commands: &mut UnboundedReceiver<MatrixCmd>,
    at: usize,
) -> Vec<(u64, usize)> {
    let messages = app.messages().iter().enumerate();
    let mut stand_ins = messages.filter(|(_, message)| message.local.is_some());
    app.timeline.selected = Some(stand_ins.nth(at).unwrap().0);
    app.perform(Action::Focus(Pane::Timeline));
    app.perform(Action::Delete);
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::TakeFileOut { send, at } => Some((send, at)),
            _ => None,
        })
        .collect()
}

/// Whether a file that is with the worker is being written into the send queue, only the worker
/// knows. The app asks it, and does what it says: a file that is out is gone, another stays.
#[test]
fn a_file_with_the_worker_is_taken_out_if_the_worker_says_so() {
    let scratch = Scratch::new("app-taken-out");
    let (mut app, mut commands) = connected();
    for n in 1..=4 {
        send_files(&mut app, &scratch, &[&format!("clip-{n}.bin")], "");
    }
    let files = ["one.txt", "two.txt", "three.txt"];
    let send = send_files(&mut app, &scratch, &files, "all\nof them");
    assert_eq!(sent(&mut commands).len(), 5);
    app.a_second_passes();
    let shown = |app: &App| -> Vec<String> {
        let shown = stand_ins(app).into_iter().map(|(body, _)| body);
        shown.filter(|body| !body.contains("clip-")).collect()
    };
    let all = shown(&app);
    assert_eq!(all.len(), 3);
    app.timeline.selected = Some(app.messages().len() - 1);
    app.perform(Action::Focus(Pane::Timeline));
    let facts = crate::menu::MessageFacts {
        connected: true,
        ..Default::default()
    };
    let last = app.messages().last().unwrap();
    let items = crate::menu::message_items(last, facts, &app.keymap);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].label, "Cancel upload");
    let hints = screen(&mut app, 120, 24);
    assert!(hints.contains("cancel upload"), "{hints}");

    let taken_out = |app: &mut App, at, taken| {
        let send = app.attach.last_send();
        app.on_matrix(MatrixEvent::FileTakenOut { send, at, taken });
    };
    // It is being written by now. (Before it are those of the first four.)
    assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 0)]);
    assert_eq!(shown(&app), all, "the worker has not answered yet");
    taken_out(&mut app, 0, false);
    assert_eq!(shown(&app), all);
    assert_eq!(toast(&app), TOO_LATE_TO_TAKE_OUT);
    // It was not, and the caption goes with the next.
    app.toast = None;
    for _ in 0..2 {
        assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 0)]);
    }
    taken_out(&mut app, 0, true);
    let said = "one.txt: upload cancelled, nothing was sent";
    assert_eq!(toast(&app), said);
    taken_out(&mut app, 0, false);
    assert_eq!(toast(&app), said, "the second Del says nothing of its own");
    let left = ["📎 two.txt · 5 B\nall\nof them", "📎 three.txt · 5 B"];
    assert_eq!(shown(&app), left);
    assert!(app.composer.is_empty());
    // One that went by the time the worker hears of it.
    assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 1)]);
    told_of(&mut app, send, 1, None);
    assert_eq!(toast(&app), TOO_LATE_TO_TAKE_OUT);
    now_has(&mut app, &[(number(send, 1), "two.txt")]);
    app.toast = None;
    taken_out(&mut app, 1, false);
    assert!(app.toast.is_none());
    // The caption went with it.
    assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 2)]);
    taken_out(&mut app, 2, true);
    assert!(shown(&app).is_empty() && app.composer.is_empty());
    app.on_matrix(MatrixEvent::FilesSent(send));
    assert_eq!(toast(&app), "three.txt: upload cancelled, nothing was sent");
    assert!(names(&app).is_empty() && app.composer.is_empty());
    assert!(!app.attach.handed.contains_key(&send));

    // The session ended at the same moment as the last one was taken out: what the worker
    // says of the rest is of no file that is left.
    let send = send_files(&mut app, &scratch, &["four.txt", "five.txt"], "");
    told_of(&mut app, send, 0, None);
    taken_out(&mut app, 1, true);
    app.toast = None;
    app.on_matrix(MatrixEvent::FilesPartlySent {
        send,
        from: 1,
        reason: "The connection stopped".to_owned(),
    });
    assert!(app.toast.is_none());
    assert!(names(&app).is_empty());
}

/// The user leaves the room before the worker answers Del, or the session ends: nobody is told
/// of the file any more, and nothing of it is kept.
#[test]
fn a_file_taken_out_is_not_told_of_once_its_room_is_gone() {
    let scratch = Scratch::new("app-taken-out-gone");
    for (ended, taken) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut app, mut commands) = connected();
        for n in 1..=4 {
            send_files(&mut app, &scratch, &[&format!("clip-{n}.bin")], "");
        }
        let send = send_files(&mut app, &scratch, &["one.txt"], "a caption");
        app.a_second_passes();
        assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 0)]);
        if ended {
            app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        } else {
            app.rooms.retain(|room| room.id != "!a");
        }
        app.toast = None;
        let at = 0;
        app.on_matrix(MatrixEvent::FileTakenOut { send, at, taken });
        assert_eq!(toast(&app), "", "{ended} {taken}");
        let stays = !ended && !taken;
        assert_eq!(app.attach.handed.contains_key(&send), stays);
        let caption = super::super::drafts::Hand::Files(send);
        assert_eq!(app.drafts.is_out(caption), stays, "{ended} {taken}");
    }
}

/// The answer about a whole send takes its stand-ins away, also if the worker told of none
/// of its files.
#[test]
fn a_send_that_comes_back_whole_leaves_no_stand_in() {
    let scratch = Scratch::new("app-fifth-back");
    let (mut app, _commands) = connected();
    for n in 1..=4 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    let fifth = send_files(&mut app, &scratch, &["5.txt"], "the fifth");
    app.a_second_passes();
    assert_eq!(stand_ins(&app).len(), 5);
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: fifth,
        reason: "5.txt does not exist".to_owned(),
    });
    assert_eq!(stand_ins(&app).len(), 4);
    assert_eq!(names(&app), ["5.txt"]);
    assert_eq!(app.composer.text(), "the fifth");
}

/// Only so many sends may be out. One more is refused, and stays in the composer until one
/// of them is through.
#[test]
fn a_send_too_many_stays_in_the_composer() {
    let scratch = Scratch::new("app-sends-full");
    let (mut app, mut commands) = connected();
    let first = send_files(&mut app, &scratch, &["first.txt"], "");
    for n in 1..MAX_SENDS_OUT {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    assert!(names(&app).is_empty());
    assert_eq!(sent(&mut commands).len(), MAX_SENDS_OUT);
    send_files(&mut app, &scratch, &["more.txt"], "and this");
    assert_eq!(names(&app), ["more.txt"]);
    assert_eq!(app.composer.text(), "and this");
    assert_eq!(toast(&app), TOO_MANY_SENDS);
    assert!(sent(&mut commands).is_empty());
    app.on_matrix(MatrixEvent::FilesSent(first));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    assert!(names(&app).is_empty() && app.composer.is_empty());
}

/// The connection restarts while a send waits to be read: it is back in the composer with its
/// caption, and the next session, which finds it noted, does not tell of it as lost. Of
/// another file it does.
#[test]
fn a_waiting_send_is_back_after_a_restart_and_not_told_as_lost() {
    let scratch = Scratch::new("app-turn-restart");
    let (mut app, mut commands) = signed_in();
    for n in 1..=4 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    send_files(&mut app, &scratch, &["5.txt"], "the fifth");
    app.a_second_passes();
    assert_eq!(stand_ins(&app).len(), 5);
    app.on_worker_crashed(true);
    assert_eq!(names(&app).len(), 5);
    assert_eq!(app.composer.text(), "the fifth");
    assert!(stand_ins(&app).is_empty());
    let (handle, mut next) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    while commands.try_recv().is_ok() {}
    app.toast = None;
    app.on_big_uploads_interrupted(vec![cut("5.txt")], 0);
    assert_eq!(toast(&app), "");
    let told = |commands: &mut UnboundedReceiver<MatrixCmd>| {
        std::iter::from_fn(|| commands.try_recv().ok()).any(|command| {
            matches!(
                command,
                MatrixCmd::BigUpload(crate::matrix::BigUploadCmd::Told)
            )
        })
    };
    assert!(told(&mut next));
    // Not twice: what a later start finds is another matter.
    app.on_big_uploads_interrupted(vec![cut("5.txt")], 0);
    assert!(toast(&app).contains("5.txt (5 B)"), "{}", toast(&app));
}

/// A room is left while a send to it is not read yet: it is shown no more, and those of
/// other rooms are.
#[test]
fn a_send_that_is_not_read_yet_is_not_shown_once_its_room_is_gone() {
    let scratch = Scratch::new("app-fifth-room-gone");
    let (mut app, _commands) = connected();
    app.open_room(1);
    for n in 1..=4 {
        send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
    }
    app.open_room(0);
    send_files(&mut app, &scratch, &["alpha.txt"], "");
    app.a_second_passes();
    assert_eq!(stand_ins(&app).len(), 1);
    app.open_room(1);
    send_files(&mut app, &scratch, &["beta.txt"], "");
    app.a_second_passes();
    app.forget_big_uploads("!a");
    assert_eq!(stand_ins(&app).len(), 5);
    app.open_room(0);
    app.show_big_uploads();
    assert!(stand_ins(&app).is_empty());
}

/// Files that were refused, that wait, are being read or came back after a restart leave
/// their number in the app's `Debug` output, not their names, their caption or the reason.
#[test]
fn the_debug_output_names_no_file_that_was_refused_or_waits() {
    let scratch = Scratch::new("app-turns-debug");
    let (mut app, _commands) = connected();
    let first = send_files(&mut app, &scratch, &["1.txt", "private-a.txt"], "");
    for _ in 2..=6 {
        send_files(&mut app, &scratch, &["private-b.txt"], "private words");
    }
    told_of(&mut app, first, 1, Some("private-a.txt does not exist"));
    let check = |app: &App| {
        // (The rooms' messages and the toast are what is on the screen.)
        for told in [
            format!("{:?}", app.attach),
            format!("{:?}", app.big_uploads),
        ] {
            assert!(!told.contains("private"), "{told}");
        }
    };
    assert!(app.attach.back.is_some());
    check(&app);
    app.on_matrix(MatrixEvent::FilesSent(first));
    assert!(format!("{:?}", app.big_uploads).contains("read_now: 5"));
    check(&app);
    app.return_handed_files_on_restart();
    assert!(format!("{:?}", app.big_uploads).contains("not_lost: 2"));
    check(&app);
}

/// Enter was pressed, and the files are being looked at on the disk, as a refused one of
/// another send comes back: those go, and it stays.
#[test]
fn files_being_checked_go_without_one_that_comes_back() {
    let scratch = Scratch::new("app-refused-checked");
    let (mut app, mut commands) = connected();
    let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
    assert_eq!(sent(&mut commands).len(), 1);
    app.set_async_fs_queries(true);
    let new = scratch.file("new.txt", b"new");
    app.attach_files(vec![upload::check(&new).unwrap()]);
    app.on_event(key(KeyCode::Enter));
    let id = app.fs_queries.pending_send.as_ref().expect("a check").id;
    told_of(&mut app, send, 1, Some("2.txt does not exist"));
    app.finish_send_attachments_check(id, vec![upload::check(&new)]);
    let gone = sent(&mut commands);
    assert_eq!(gone.len(), 1);
    assert_eq!(gone[0].1, [new]);
    assert_eq!(names(&app), ["2.txt"]);
}

#[test]
fn files_the_worker_has_taken_are_forgotten() {
    let scratch = Scratch::new("app-taken");
    let notes = scratch.file("notes.txt", b"hello");
    let (mut app, mut commands) = connected();
    app.on_event(InputEvent::Paste(notes.display().to_string()));
    type_text(&mut app, "the caption");
    app.on_event(key(KeyCode::Enter));
    assert_eq!(sent(&mut commands).len(), 1);
    app.on_matrix(MatrixEvent::FilesSent(app.attach.last_send()));
    // Every send is answered: nothing is kept to be given back.
    app.on_matrix(MatrixEvent::FilesNotSent {
        send: app.attach.last_send(),
        reason: "late".to_owned(),
    });
    assert!(app.attachments().is_empty());
    assert!(app.composer.is_empty());
}

#[test]
fn browser_caps_pending_in_memory_bytes_while_allowing_picked_files() {
    use crate::files::PickedFile;
    use crate::platform::Platform;

    let (mut app, _commands) = connected();
    app.platform = Platform::Browser;

    let make_bytes = |name: &str, len: usize| Chosen {
        source: Source::Bytes {
            name: name.to_owned(),
            mime: "application/octet-stream".to_owned(),
            data: vec![1u8; len].into(),
            video: None,
            small: None,
        },
        name: name.to_owned(),
        size: len as u64,
    };

    // Two 16 MiB in-memory attachments hit the 32 MiB browser cap cleanly.
    assert_eq!(
        app.attach_files(vec![make_bytes("a.bin", 16 * 1024 * 1024)]),
        1
    );
    assert_eq!(app.pending_browser_bytes(), 16 * 1024 * 1024);
    assert_eq!(
        app.attach_files(vec![make_bytes("b.bin", 16 * 1024 * 1024)]),
        1
    );
    assert_eq!(app.pending_browser_bytes(), 32 * 1024 * 1024);

    // One more in-memory byte is refused even in another room.
    app.open_room(1);
    assert_eq!(app.attach_files(vec![make_bytes("c.bin", 1)]), 0);
    assert!(
        toast(&app).contains("Too many files waiting in memory"),
        "{}",
        toast(&app)
    );

    // Spilled-over `Source::Picked` files stay outside wasm memory and are still accepted.
    let picked = Chosen {
        source: Source::Picked(PickedFile::sized(
            "d.bin",
            "application/octet-stream",
            15_000_000,
        )),
        name: "d.bin".to_owned(),
        size: 15_000_000,
    };
    assert_eq!(app.attach_files(vec![picked]), 1);
    assert_eq!(app.pending_browser_bytes(), 32 * 1024 * 1024);
}

#[test]
fn picking_same_file_twice_is_caught_even_after_spilling_to_picked() {
    use crate::files::PickedFile;

    let (mut app, _) = connected();
    app.set_platform(crate::platform::Platform::Browser);

    // First pick fits in memory as Source::Bytes (12 MB).
    let size = 12_000_000u64;
    let first = Chosen {
        source: Source::Bytes {
            name: "photo.jpg".to_owned(),
            mime: "image/jpeg".to_owned(),
            data: vec![0x42u8; size as usize].into(),
            video: None,
            small: None,
        },
        name: "photo.jpg".to_owned(),
        size,
    };
    assert_eq!(app.attach_files(vec![first]), 1);

    // Second pick of the exact same photo spills to Source::Picked -> still caught.
    let spilled_dup = Chosen {
        source: Source::Picked(
            PickedFile::sized("photo.jpg", "image/jpeg", size).with_last_modified(1_700_000),
        ),
        name: "photo.jpg".to_owned(),
        size,
    };
    assert_eq!(app.attach_files(vec![spilled_dup]), 0);
    assert!(toast(&app).contains("already attached"), "{}", toast(&app));

    // Two spilled picks with same name, size, and last_modified -> caught.
    let video_a = Chosen {
        source: Source::Picked(
            PickedFile::sized("clip.mp4", "video/mp4", 25_000_000).with_last_modified(1_700_001),
        ),
        name: "clip.mp4".to_owned(),
        size: 25_000_000,
    };
    let video_b = Chosen {
        source: Source::Picked(
            PickedFile::sized("clip.mp4", "video/mp4", 25_000_000).with_last_modified(1_700_001),
        ),
        name: "clip.mp4".to_owned(),
        size: 25_000_000,
    };
    let video_different_time = Chosen {
        source: Source::Picked(
            PickedFile::sized("clip.mp4", "video/mp4", 25_000_000).with_last_modified(1_700_999),
        ),
        name: "clip.mp4".to_owned(),
        size: 25_000_000,
    };
    assert_eq!(app.attach_files(vec![video_a]), 1);
    assert_eq!(app.attach_files(vec![video_b]), 0);
    assert_eq!(app.attach_files(vec![video_different_time]), 1);
}
