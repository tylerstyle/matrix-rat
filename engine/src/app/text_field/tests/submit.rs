//! The button and the key bar's Enter that hand in what a text field holds: they do what Enter
//! does there, and can be pressed only while that does something.

use tokio::sync::mpsc::UnboundedReceiver;

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::text_field::EnterHint;
use crate::app::text_field::tests::cases::{info, login, new_popup, picked_person};
use crate::app::text_field::tests::{demo, draw_at, edit, press, sent, shell};
use crate::input::ShellCommand;
use crate::manage::{InfoRow, NewPopup, PreviewButton, Stage as NewStage};
use crate::matrix::MatrixCmd;
use crate::modal::{EmojiPicker, IgnoredUsersPopup, Modal};
use crate::ui::hit::{HitId, InputTarget};

#[test]
fn submit_sends_or_does_what_enter_does() {
    // The composer: the Send action.
    let (mut app, mut commands) = demo();
    edit(&mut app, "hello", 5);
    shell(&mut app, ShellCommand::Submit);
    assert_eq!(sent(&mut commands), 1);
    assert!(app.composer.is_empty());
    // From the messages too: the field shows the draft there.
    app.composer.set_text("again");
    app.focus = Pane::Timeline;
    shell(&mut app, ShellCommand::Submit);
    assert_eq!(sent(&mut commands), 1);
    // The room filter: the room the list's cursor is on opens.
    let (mut app, _commands) = demo();
    app.focus = Pane::Sidebar;
    edit(&mut app, "design", 6);
    let want = app.cursor_room().unwrap();
    assert_ne!(Some(want), app.open_index());
    shell(&mut app, ShellCommand::Submit);
    assert_eq!(app.open_index(), Some(want));
    assert_eq!(app.focus, Pane::Composer);
    // A popup's field: its Enter (here: on to the next field).
    let (mut app, _commands) = demo();
    app.modal = Some(Modal::Login(login(0)));
    shell(&mut app, ShellCommand::Submit);
    assert_eq!(app.text_focus().unwrap().label(), "Username");
}

/// What the matrix side was asked for, typing notices aside.
fn asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> usize {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter(|command| !matches!(command, MatrixCmd::Typing { .. }))
        .count()
}

fn new_focus(app: &App) -> usize {
    match &app.modal {
        Some(Modal::New(popup)) if popup.busy.is_none() => popup.focus,
        _ => panic!("the popup is gone or busy"),
    }
}

/// The fields of the forms to create a room or a space, and the knock's reason, say
/// Next: their Enter, and so Submit, steps to the next slot and submits nothing.
#[test]
fn submit_in_a_field_that_says_next_steps_on_as_enter_does() {
    let (mut app, mut commands) = demo();
    new_popup(&mut app, NewStage::Create).name.set("Lunch");
    shell(&mut app, ShellCommand::Submit);
    assert_eq!(new_focus(&app), NewPopup::TOPIC);
    let focus = app.text_focus().unwrap();
    assert_eq!(
        (focus.label(), focus.text(), focus.submit_label()),
        ("Topic", "", "Next")
    );
    assert_eq!(focus.enter_hint(), EnterHint::Next);
    // On from the topic: the access switch, where nothing is typed.
    shell(&mut app, ShellCommand::Submit);
    assert_eq!(new_focus(&app), NewPopup::ACCESS);
    assert!(app.text_focus().is_none());
    // A public room's address: on to the Create button.
    let popup = new_popup(&mut app, NewStage::Create);
    popup.name.set("Lunch");
    popup.public = true;
    popup.focus = NewPopup::EXTRA;
    shell(&mut app, ShellCommand::Submit);
    assert_eq!(new_focus(&app), NewPopup::BUTTON);
    assert!(app.text_focus().is_none());
    // A space's name: on to its topic.
    new_popup(&mut app, NewStage::CreateSpace).name.set("Rats");
    shell(&mut app, ShellCommand::Submit);
    assert_eq!(new_focus(&app), NewPopup::TOPIC);
    assert_eq!(app.text_focus().unwrap().label(), "Topic");
    // The knock's reason: on to the first button, without knocking.
    new_popup(&mut app, NewStage::Preview)
        .preview_reason
        .set("Ann sent me");
    shell(&mut app, ShellCommand::Submit);
    assert_eq!(new_focus(&app), 1);
    assert!(app.text_focus().is_none());
    match &app.modal {
        Some(Modal::New(popup)) => {
            assert_eq!(popup.preview_button_at(1), Some(PreviewButton::Join));
            assert_eq!(popup.preview_reason.as_str(), "Ann sent me");
        }
        _ => unreachable!(),
    }
    // Nothing was created, joined or asked for.
    assert_eq!(asked(&mut commands), 0);
}

/// With a person picked from the search, Submit takes that person as Enter does.
#[test]
fn submit_on_a_picked_person_takes_them() {
    // To invite: their ID into the field; the button invites again.
    let (mut app, mut commands) = demo();
    picked_person(new_popup(&mut app, NewStage::Invite));
    shell(&mut app, ShellCommand::Submit);
    let focus = app.text_focus().unwrap();
    assert_eq!(
        (focus.text(), focus.submit_label()),
        ("@bob:example.org", "Invite")
    );
    assert!(matches!(&app.modal, Some(Modal::New(p)) if p.busy.is_none()));
    assert_eq!(asked(&mut commands), 0);
    // To start a chat: their profile, where the chat starts.
    picked_person(new_popup(&mut app, NewStage::Direct));
    shell(&mut app, ShellCommand::Submit);
    assert!(matches!(app.modal, Some(Modal::UserInfo(_))));
}

#[test]
fn submit_enabled_tracks_when_submit_acts() {
    // Composer: empty or whitespace-only disables Submit; text enables it.
    let (mut app, mut commands) = demo();
    assert!(!app.text_focus().unwrap().submit_enabled());
    edit(&mut app, "   ", 3);
    assert!(!app.text_focus().unwrap().submit_enabled());
    shell(&mut app, ShellCommand::Submit);
    assert_eq!(sent(&mut commands), 0);
    edit(&mut app, "hello", 5);
    assert!(app.text_focus().unwrap().submit_enabled());
    shell(&mut app, ShellCommand::Submit);
    assert_eq!(sent(&mut commands), 1);
    assert!(!app.text_focus().unwrap().submit_enabled());

    // Room filter: matching rooms enable Open; unmatched filter disables Open.
    app.focus = Pane::Sidebar;
    assert!(app.text_focus().unwrap().submit_enabled());
    edit(&mut app, "zzzz-no-room-matches", 20);
    assert!(!app.text_focus().unwrap().submit_enabled());

    // Global search: empty (no hits, nothing pending) disables Search; typing arms
    // pending_at and enables Search; empty results disable Search; hits enable Open.
    let mut app = App::demo();
    app.modal = Some(Modal::GlobalSearch(
        crate::app::global_search::GlobalSearch::new(1),
    ));
    let focus = app.text_focus().unwrap();
    assert_eq!(focus.submit_label(), "Search");
    assert!(!focus.submit_enabled());
    edit(&mut app, "zzzz-missing", 12);
    assert!(app.text_focus().unwrap().submit_enabled());
    shell(&mut app, ShellCommand::Submit);
    let focus = app.text_focus().unwrap();
    assert_eq!(focus.submit_label(), "Search");
    assert!(!focus.submit_enabled());
    edit(&mut app, "event", 5);
    shell(&mut app, ShellCommand::Submit);
    let focus = app.text_focus().unwrap();
    assert_eq!(focus.submit_label(), "Open");
    assert!(focus.submit_enabled());

    // In-room search: empty query disables Find; non-empty enables Find.
    let (mut app, _commands) = demo();
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::Search);
    assert!(!app.text_focus().unwrap().submit_enabled());
    edit(&mut app, "rust", 4);
    assert!(app.text_focus().unwrap().submit_enabled());

    // Command palette: matches enable Run; unmatched filter disables Run.
    let (mut app, _commands) = demo();
    app.perform(Action::OpenPalette);
    assert!(app.text_focus().unwrap().submit_enabled());
    edit(&mut app, "zzzz-no-command-matches", 23);
    assert!(!app.text_focus().unwrap().submit_enabled());

    // Emoji picker: empty results disable Pick.
    let (mut app, _commands) = demo();
    app.modal = Some(Modal::Emoji(EmojiPicker::for_reaction(
        0,
        "$event:example.org".into(),
    )));
    assert!(app.text_focus().unwrap().submit_enabled());
    edit(&mut app, "zzzz-no-emoji-matches", 21);
    assert!(!app.text_focus().unwrap().submit_enabled());

    // RoomInfo filter: blind filter disables Select.
    let (mut app, _commands) = demo();
    info(&mut app).details = Some(crate::matrix::RoomDetails {
        name: "Room".into(),
        members: vec![crate::matrix::RoomMember::default()],
        ..crate::matrix::RoomDetails::default()
    });
    assert!(app.text_focus().unwrap().submit_enabled());
    edit(&mut app, "zzzz-no-member-matches", 22);
    assert!(!app.text_focus().unwrap().submit_enabled());

    // RoomInfo filter: hidden when details are absent or Members filter is off-screen.
    let (mut app, _commands) = demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    let _ = info(&mut app);
    draw_at(&mut app, 36, 23);
    assert!(app.text_focus().is_none());
    info(&mut app).details = Some(crate::matrix::RoomDetails {
        name: "Room".into(),
        topic: "Long topic to push members below the fold on a phone.".into(),
        members: (0..4)
            .map(|i| crate::matrix::RoomMember {
                user_id: format!("@u{i}:example.org"),
                name: format!("User {i}"),
                ..crate::matrix::RoomMember::default()
            })
            .collect(),
        ..crate::matrix::RoomDetails::default()
    });
    draw_at(&mut app, 36, 23);
    assert!(app.text_focus().is_none());
    info(&mut app).select(InfoRow::Member(0));
    draw_at(&mut app, 36, 23);
    assert_eq!(app.text_focus().map(|f| f.label()), Some("Filter"));

    // Tapping Members filter on a tall phone keeps the filter in view and focused
    // when the viewport shrinks (soft keyboard opening).
    let (mut app, _commands) = demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    info(&mut app).details = Some(crate::matrix::RoomDetails {
        name: "Room".into(),
        topic: "Long topic to push members below the fold when the keyboard opens.".into(),
        members: (0..4)
            .map(|i| crate::matrix::RoomMember {
                user_id: format!("@u{i}:example.org"),
                name: format!("User {i}"),
                ..crate::matrix::RoomMember::default()
            })
            .collect(),
        ..crate::matrix::RoomDetails::default()
    });
    draw_at(&mut app, 41, 39);
    let filter_cell = app
        .hits
        .rect_of(HitId::Input(InputTarget::InfoFilter))
        .expect("Members filter visible at 41x39");
    press(
        &mut app,
        crate::input::MouseButton::Left,
        (filter_cell.x, filter_cell.y),
    );
    draw_at(&mut app, 41, 18);
    assert!(
        app.hits
            .rect_of(HitId::Input(InputTarget::InfoFilter))
            .is_some()
    );
    assert_eq!(app.text_focus().map(|f| f.label()), Some("Filter"));

    // Ignored users filter: empty matches disable Unignore.
    let (mut app, _commands) = demo();
    app.modal = Some(Modal::IgnoredUsers(IgnoredUsersPopup::new(&[
        "@ann:example.org".to_owned(),
    ])));
    assert!(app.text_focus().unwrap().submit_enabled());
    edit(&mut app, "zzzz", 4);
    assert!(!app.text_focus().unwrap().submit_enabled());
}
