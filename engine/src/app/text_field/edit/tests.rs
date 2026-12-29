use super::splice;
use crate::action::Pane;
use crate::app::App;
use crate::app::text_field::tests::{demo, edit, typing};
use crate::app::text_field::{LineTarget, TextKind};
use crate::complete::{Member, MentionKind, MentionMark};
use crate::input::InputEvent;
use crate::modal::Modal;
use crate::ui::hit::InputTarget;

/// Autocorrect before or after a pill keeps it; a change over it makes it look for
/// its text again, as typing over it does.
#[test]
fn a_composer_edit_is_one_splice_that_the_pills_follow() {
    let (mut app, _commands) = demo();
    app.composer.set_text("hi Alice how");
    app.complete.marks = vec![MentionMark {
        kind: MentionKind::User {
            label: "Alice".into(),
            user_id: "@alice:example.org".into(),
        },
        at: Some(3),
    }];
    edit(&mut app, "hello Alice how", 5);
    assert_eq!(
        (app.composer.text(), app.composer.cursor()),
        ("hello Alice how", 5)
    );
    assert_eq!(app.complete.marks[0].at, Some(6));
    edit(&mut app, "hello Alice, how are you", 24);
    assert_eq!(app.complete.marks[0].at, Some(6));
    edit(&mut app, "hello Alicia, how are you", 12);
    assert_eq!(app.complete.marks[0].at, None);
    assert_eq!(app.composer.text(), "hello Alicia, how are you");
}

#[test]
fn the_splice_is_the_common_start_and_end() {
    assert_eq!(splice("hello", "hello"), (5, 5, 5));
    assert_eq!(splice("", "abc"), (0, 0, 3));
    assert_eq!(splice("abc", ""), (0, 3, 0));
    assert_eq!(splice("hi Alice", "hello Alice"), (1, 2, 5));
    // A repeated letter: the start is taken first, so the end is what is left.
    assert_eq!(splice("aa", "aaa"), (2, 2, 3));
    // Never inside a character: é and è share their first byte.
    assert_eq!(splice("é", "è"), (0, 2, 2));
    assert_eq!(splice("xé", "xè"), (1, 3, 3));
    assert_eq!(splice("éx", "èx"), (0, 2, 2));
}

#[test]
fn a_composer_edit_types_the_notice_but_an_empty_one_does_nothing() {
    let (mut app, mut commands) = demo();
    edit(&mut app, "hello", 5);
    assert_eq!(typing(&mut commands), [true]);
    // The same text and caret again: nothing at all, though a notice would be due.
    app.typing_sent = None;
    app.dirty = false;
    edit(&mut app, "hello", 5);
    assert!(typing(&mut commands).is_empty());
    assert!(!app.dirty);
    // Only the caret: drawn again, but no notice.
    edit(&mut app, "hello", 2);
    assert!(typing(&mut commands).is_empty());
    assert!(app.dirty);
    assert_eq!(app.composer.cursor(), 2);
    // Typed on, and emptied: the notice, then its end.
    edit(&mut app, "he-llo", 3);
    assert_eq!(typing(&mut commands), [true]);
    edit(&mut app, "", 0);
    assert_eq!(typing(&mut commands), [false]);
}

#[test]
fn an_edited_path_is_text_not_an_attachment() {
    let scratch = crate::upload::tests::Scratch::new("text-field-edit");
    let file = scratch.file("notes.txt", b"hello");
    let path = file.display().to_string();
    let (mut app, _commands) = demo();
    edit(&mut app, &path, path.len());
    assert_eq!(app.composer.text(), path);
    assert!(app.attachments().is_empty());
    // Pasted, the same path is a file.
    app.composer.take();
    app.on_event(InputEvent::Paste(path.clone()));
    assert_eq!(app.attachments().len(), 1);
}

#[test]
fn an_edit_from_the_messages_takes_the_focus_to_the_composer() {
    let (mut app, _commands) = demo();
    app.focus = Pane::Timeline;
    app.timeline.selected = Some(0);
    let focus = app.text_focus().unwrap();
    assert_eq!(focus.kind(), TextKind::Composer);
    assert!(!focus.focused());
    // Nothing changed: the focus stays.
    edit(&mut app, "", 0);
    assert_eq!(app.focus, Pane::Timeline);
    edit(&mut app, "x", 1);
    assert_eq!(app.focus, Pane::Composer);
    assert_eq!(app.timeline.selected, None);
    assert_eq!(app.composer.text(), "x");
    assert!(app.text_focus().unwrap().focused());
}

#[test]
fn a_composer_edit_opens_the_completion_as_typing_does() {
    let (mut app, _commands) = demo();
    let room_id = app.rooms[0].id.clone();
    app.on_room_members(
        room_id,
        vec![Member {
            user_id: "@alice:example.org".into(),
            display_name: "Alice".into(),
        }],
        true,
    );
    edit(&mut app, "hi @Ali", 7);
    assert!(app.complete.active.is_some());
}

/// The caret comes from our own shell, but nothing from outside may panic.
#[test]
fn the_caret_is_clamped() {
    let (mut app, _commands) = demo();
    // Line breaks as a paste's, a tab as typed; past the end: at the end.
    edit(&mut app, "a\r\nb\tc", 99);
    assert_eq!(
        (app.composer.text(), app.composer.cursor()),
        ("a\nb    c", 8)
    );
    // Inside é: before it.
    edit(&mut app, "héllo", 2);
    assert_eq!((app.composer.text(), app.composer.cursor()), ("héllo", 1));
    // A line target alike.
    app.focus = Pane::Sidebar;
    edit(&mut app, "héllo", 99);
    assert_eq!(
        (app.sidebar.filter.as_str(), app.sidebar.filter.cursor()),
        ("héllo", 6)
    );
    edit(&mut app, "héllo", 2);
    assert_eq!(app.sidebar.filter.cursor(), 1);
    edit(&mut app, "two\nlines", 4);
    assert_eq!(app.sidebar.filter.as_str(), "two lines");
}

#[test]
fn login_edit_line_clears_error_when_text_changes() {
    let mut app = App::demo();
    let mut form = crate::modal::LoginForm::new(None);
    form.set_attempt_error("Bad homeserver".to_owned());
    app.modal = Some(Modal::Login(form));
    let target = LineTarget::Input(InputTarget::Login(0));
    // Editing to the existing value ("matrix.org") does not change the field.
    let _ = app.edit_line(target, |field| field.set_text("matrix.org", 10));
    assert!(matches!(
        &app.modal,
        Some(Modal::Login(form)) if form.error.as_deref() == Some("Bad homeserver")
    ));
    // Changing the text clears the stale attempt error.
    let _ = app.edit_line(target, |field| field.set_text("example.org", 11));
    match &app.modal {
        Some(Modal::Login(form)) => assert_eq!(form.error, None),
        other => panic!("expected login modal: {other:?}"),
    }

    // NeedLogin and blocked errors stay visible while editing.
    app.modal = Some(Modal::Login(crate::modal::LoginForm::new(Some(
        "Session ended".to_owned(),
    ))));
    let _ = app.edit_line(target, |field| field.set_text("example.org", 11));
    assert!(matches!(
        &app.modal,
        Some(Modal::Login(form)) if form.error.as_deref() == Some("Session ended")
    ));
    app.modal = Some(Modal::Login(crate::modal::LoginForm::blocked(
        crate::matrix::Hold::Keyring,
        "Keyring locked".to_owned(),
    )));
    let _ = app.edit_line(target, |field| field.set_text("example.org", 11));
    assert!(matches!(
        &app.modal,
        Some(Modal::Login(form)) if form.error.as_deref() == Some("Keyring locked")
    ));
}
