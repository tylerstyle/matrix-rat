use std::path::PathBuf;

use super::{MAX_SENDS_OUT, TOO_MANY_SENDS};
use crate::action::Action;
use crate::app::ComposeMode;
use crate::app::attach::tests::{
    connected, key, names, paths, screen, send_files, sent, toast, told_of, type_text,
};
use crate::format::Outgoing;
use crate::input::{InputEvent, KeyCode};
use crate::matrix::{MatrixCmd, MatrixEvent};
use crate::upload;
use crate::upload::tests::Scratch;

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
