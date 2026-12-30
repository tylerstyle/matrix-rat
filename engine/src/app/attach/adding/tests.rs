use std::path::PathBuf;

use crate::action::{Action, Pane};
use crate::app::attach::tests::{
    click, connected, find, key, names, paths, remote, screen, send_files, sent, toast, told_of,
    type_text,
};
use crate::app::{App, ComposeMode};
use crate::format::Outgoing;
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
use crate::matrix::MatrixEvent;
use crate::model::Room;
use crate::model::RoomKind;
use crate::upload::tests::Scratch;
use crate::upload::{Chosen, Source};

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
