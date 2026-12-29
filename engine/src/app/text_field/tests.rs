pub(super) mod cases;

use std::collections::BTreeSet;
use std::path::Path;

use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::app::question::About;
use crate::devices::{ExportForm, KeysStage};
use crate::input::InputEvent;
use crate::manage::{Confirm, InfoRow, OnTop, PreviewButton, Stage as NewStage};
use crate::matrix::{MatrixCmd, MatrixHandle, RoomDetails};
use crate::modal::{EmojiPicker, IgnoredUsersPopup, PollFormSlot, RecoveryForm, SettingsMenu};
use crate::people::OwnProfilePopup;
use crate::saved::{RemindForm, SavedPopup, Stage as SavedStage};
use crate::ui::hit::HitId;
use cases::{cases, info, keys, login, new_popup, own_profile, picked_person, poll_form, secret};

pub(super) fn demo() -> (App, UnboundedReceiver<MatrixCmd>) {
    let mut app = App::demo();
    let (handle, commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    (app, commands)
}

pub(super) fn edit(app: &mut App, text: &str, cursor: usize) {
    app.on_event(InputEvent::Edit {
        text: text.to_owned(),
        cursor,
    });
}

pub(super) fn shell(app: &mut App, command: ShellCommand) {
    app.on_event(InputEvent::Shell(command));
}

/// The typing notices sent since the last look; anything else sent is forgotten.
pub(super) fn typing(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<bool> {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            MatrixCmd::Typing { typing, .. } => Some(typing),
            _ => None,
        })
        .collect()
}

pub(super) fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> usize {
    std::iter::from_fn(|| commands.try_recv().ok())
        .filter(|command| matches!(command, MatrixCmd::Send { .. }))
        .count()
}

/// Every text target by name: a target added later does not compile here until the
/// table below has a case for it.
fn name(target: InputTarget) -> &'static str {
    match target {
        InputTarget::Login(_) => "Login",
        InputTarget::Recovery => "Recovery",
        InputTarget::DownloadDir => "DownloadDir",
        InputTarget::EmojiQuery => "EmojiQuery",
        InputTarget::PaletteQuery => "PaletteQuery",
        InputTarget::SearchQuery => "SearchQuery",
        InputTarget::GlobalSearchQuery => "GlobalSearchQuery",
        InputTarget::NewField(_) => "NewField",
        InputTarget::InfoEdit(_) => "InfoEdit",
        InputTarget::InfoFilter => "InfoFilter",
        InputTarget::VerifyPassword => "VerifyPassword",
        InputTarget::IgnoredFilter => "IgnoredFilter",
        InputTarget::ReportReason => "ReportReason",
        InputTarget::ReasonConfirm => "ReasonConfirm",
        InputTarget::BanReason => "BanReason",
        InputTarget::Devices(_) => "Devices",
        InputTarget::OwnProfileName => "OwnProfileName",
        InputTarget::OwnProfileAvatar => "OwnProfileAvatar",
        InputTarget::RoomSettingEncrypt => "RoomSettingEncrypt",
        InputTarget::RoomSettingAvatar => "RoomSettingAvatar",
        InputTarget::RoomSettingAlias => "RoomSettingAlias",
        InputTarget::PollQuestion => "PollQuestion",
        InputTarget::PollAnswer(_) => "PollAnswer",
        InputTarget::StickerFilter => "StickerFilter",
        InputTarget::ThreadsFilter => "ThreadsFilter",
        InputTarget::Keyword => "Keyword",
        InputTarget::Reminder => "Reminder",
    }
}

/// `text_focus` and `Edit` on every text target: what the shell is told, and an edit
/// that changes the text and runs what a paste into the target runs after.
#[test]
fn every_text_target_is_mirrored_and_edited() {
    let mut seen = BTreeSet::new();
    for case in cases() {
        let (mut app, _commands) = demo();
        (case.setup)(&mut app);
        let what = case.label;
        let focus = app
            .text_focus()
            .unwrap_or_else(|| panic!("{what}: no target"));
        assert_eq!(
            (focus.kind(), focus.label(), focus.text(), focus.cursor()),
            (case.kind, case.label, case.text, case.cursor),
            "{what}"
        );
        assert_eq!(
            (focus.submit_label(), focus.enter_hint()),
            (case.submit, case.enter),
            "{what}"
        );
        assert!(focus.focused(), "{what}");
        seen.insert(match app.text_target() {
            Some(Target::Composer { .. }) => "Composer",
            Some(Target::Line(LineTarget::RoomFilter)) => "RoomFilter",
            Some(Target::Line(LineTarget::Input(target))) => name(target),
            None => unreachable!(),
        });
        if let Some(hook) = case.hook {
            assert!(
                !hook(&app),
                "{what}: the hook's mark is there before the edit"
            );
        }

        app.dirty = false;
        edit(&mut app, case.typed, 1);
        let after = app.text_focus().unwrap_or_else(|| panic!("{what}: gone"));
        assert_eq!((after.text(), after.cursor()), (case.typed, 1), "{what}");
        assert!(app.dirty, "{what}");
        if let Some(hook) = case.hook {
            assert!(hook(&app), "{what}: the hook did not run");
        }
        // The caret alone moves.
        edit(&mut app, case.typed, case.typed.len());
        let after = app.text_focus().unwrap();
        assert_eq!(
            (after.text(), after.cursor()),
            (case.typed, case.typed.len())
        );
    }
    let all: BTreeSet<_> = [
        "Composer",
        "RoomFilter",
        "Login",
        "Recovery",
        "DownloadDir",
        "EmojiQuery",
        "PaletteQuery",
        "SearchQuery",
        "GlobalSearchQuery",
        "NewField",
        "InfoEdit",
        "InfoFilter",
        "VerifyPassword",
        "IgnoredFilter",
        "ReportReason",
        "ReasonConfirm",
        "BanReason",
        "Devices",
        "OwnProfileName",
        "OwnProfileAvatar",
        "RoomSettingEncrypt",
        "RoomSettingAvatar",
        "RoomSettingAlias",
        "PollQuestion",
        "PollAnswer",
        "StickerFilter",
        "ThreadsFilter",
        "Keyword",
        "Reminder",
    ]
    .into();
    assert_eq!(seen, all);
}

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

/// How a key of the key bar comes in: as the browser's shell sends a tap on it (the
/// bar's `Ctrl` and `Alt` are the app's, the shell keeps them in step), or as a click
/// on the bar the engine drew. Both go through `App::press_bar_key`.
#[derive(Debug, Clone, Copy)]
pub(super) enum Via {
    Shell,
    Click,
}

/// The demo on a phone in the browser, with the key bar.
pub(super) fn phone() -> (App, UnboundedReceiver<MatrixCmd>) {
    let (mut app, commands) = demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    (app, commands)
}

/// A press of `key` on the key bar, the way `via` says.
pub(super) fn bar(app: &mut App, key: crate::keybar::BarKey, via: Via) {
    match via {
        Via::Shell => {
            // What `Shell::press_bar_key` does with a tap on the bar.
            if let Some(event) = app.press_bar_key(key) {
                app.on_event(event);
            }
        }
        Via::Click => {
            draw_at(app, 41, 23);
            let rect = app
                .hits
                .rect_of(crate::ui::hit::HitId::KeyBar(key))
                .unwrap_or_else(|| panic!("{key:?} on the bar"));
            press(app, crate::input::MouseButton::Left, (rect.x, rect.y));
        }
    }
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
fn focus_text_moves_from_the_messages_to_the_composer_only() {
    let (mut app, _commands) = demo();
    app.focus = Pane::Timeline;
    shell(&mut app, ShellCommand::FocusText);
    assert_eq!(app.focus, Pane::Composer);
    // The room list's field is its filter: the focus stays.
    app.focus = Pane::Sidebar;
    shell(&mut app, ShellCommand::FocusText);
    assert_eq!(app.focus, Pane::Sidebar);
    // Behind a popup, nothing moves.
    app.focus = Pane::Timeline;
    app.modal = Some(Modal::Login(login(0)));
    shell(&mut app, ShellCommand::FocusText);
    assert_eq!(app.focus, Pane::Timeline);
    assert!(matches!(app.modal, Some(Modal::Login(_))));
}

#[test]
fn palette_opens_as_its_key_does() {
    let (mut app, _commands) = demo();
    shell(&mut app, ShellCommand::Palette);
    assert!(matches!(app.modal, Some(Modal::Palette(_))));
    // Over another popup, the action refuses as it does for the key.
    let (mut app, _commands) = demo();
    app.modal = Some(Modal::Login(login(0)));
    shell(&mut app, ShellCommand::Palette);
    assert!(matches!(app.modal, Some(Modal::Login(_))));
}

/// Draws `app` once at `width` x `height`, for its hit map.
pub(super) fn draw_at(app: &mut App, width: u16, height: u16) {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
}

/// What a user sees.
pub(super) fn screen(app: &mut App) -> String {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    let cells = terminal.backend().buffer();
    cells
        .content()
        .chunks(100)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
        .collect()
}

/// A press and release of `button` on the cell `(column, row)`.
pub(super) fn press(app: &mut App, button: crate::input::MouseButton, (column, row): (u16, u16)) {
    use crate::input::{MouseEvent, MouseEventKind};

    for kind in [MouseEventKind::Down(button), MouseEventKind::Up(button)] {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    }
}

#[test]
fn tapping_member_filter_clears_open_confirmation_on_another_row() {
    let (mut app, _commands) = demo();
    app.set_platform(crate::platform::Platform::Browser);
    info(&mut app).details = Some(crate::matrix::RoomDetails {
        name: "Room".into(),
        members: vec![crate::matrix::RoomMember::default()],
        ..crate::matrix::RoomDetails::default()
    });
    info(&mut app).select(InfoRow::Leave);
    app.set_window_asks(Some(About::Row(Confirm::Leave)));
    draw_at(&mut app, 80, 50);
    let cell = app
        .hits
        .rect_of(HitId::Input(InputTarget::InfoFilter))
        .expect("filter on screen");
    press(&mut app, crate::input::MouseButton::Left, (cell.x, cell.y));
    assert!(matches!(info(&mut app).current(), Some(InfoRow::Member(_))));
    assert_eq!(app.window_asks(), None);
}

/// The caret the composer last had survives the keyboard closing, a tap on a message
/// and the composer's menu (a long press), and "Line break" there goes in at it, not at
/// the start of the draft.
#[test]
fn the_composer_keeps_its_caret_through_a_blur_a_tap_on_a_message_and_the_menu() {
    use crate::input::MouseButton;
    use crate::ui::hit::HitId;

    for (cursor, want, want_cursor) in [(5, "aa\nbb\n", 6), (2, "aa\n\nbb", 3)] {
        let (mut app, _commands) = demo();
        draw_at(&mut app, 100, 30);
        shell(&mut app, ShellCommand::FocusText);
        edit(&mut app, "aa\nbb", cursor);
        draw_at(&mut app, 100, 30);
        assert_eq!(app.composer.cursor(), cursor, "after drawing");

        // A tap on a message: the messages have the focus, the draft and caret stay.
        let message = (0..30u16)
            .flat_map(|row| (0..100u16).map(move |column| (column, row)))
            .find(|&(column, row)| matches!(app.hits.at(column, row), Some(HitId::Message(_))))
            .expect("a message on screen");
        press(&mut app, MouseButton::Left, message);
        assert_eq!(app.focus, Pane::Timeline);
        assert_eq!(app.composer.text(), "aa\nbb");
        assert_eq!(app.composer.cursor(), cursor, "a tap on a message");

        // The menu of the box, and its "Line break".
        draw_at(&mut app, 100, 30);
        let rect = app.hits.rect_of(HitId::ComposerText).expect("the box");
        press(&mut app, MouseButton::Right, (rect.x, rect.y));
        let index = match &app.modal {
            Some(Modal::Menu(menu)) => menu
                .items
                .iter()
                .position(|item| item.label == "Line break")
                .expect("Line break in the box's menu"),
            other => panic!("expected the box's menu, got {other:?}"),
        };
        assert_eq!(app.composer.cursor(), cursor, "opening the menu");
        app.run_menu_at(index);
        assert_eq!(app.composer.text(), want);
        assert_eq!(app.composer.cursor(), want_cursor);
        assert_eq!(app.focus, Pane::Composer);
    }
}

/// What a shell asks to tell an `input` that changes nothing from one that does: the
/// text in focus, secrets included, compared without copying it.
#[test]
fn the_text_in_focus_can_be_compared_without_copying_it() {
    let (mut app, _commands) = demo();
    app.composer.set_text("hi there");
    assert!(app.active_text_matches("hi there"));
    assert!(!app.active_text_matches("hi"));

    app.focus = Pane::Sidebar;
    app.sidebar.filter.set("ru");
    assert!(app.active_text_matches("ru"));
    assert!(!app.active_text_matches("hi there"));

    app.modal = Some(Modal::Login(login(2)));
    assert!(app.active_text_matches("pw"));
    assert!(!app.active_text_matches("p"));

    // No target (the help covers the composer): nothing matches, not even "".
    app.modal = None;
    app.help_open = true;
    assert!(!app.active_text_matches(""));
    assert!(!app.active_text_matches("ru"));
}

/// The cell just left of a field's value (its label's last cell) on the screen drawn
/// now: the hit there is the label's (or the row's), a text hit, and not the value's.
fn label_cell_of(app: &App, target: InputTarget, what: &str) -> (u16, u16) {
    use crate::ui::hit::HitId;

    let value = app
        .hits
        .rect_of(HitId::Input(target))
        .unwrap_or_else(|| panic!("{what}: the value was not drawn"));
    assert_eq!(
        app.text_focus_rect(),
        Some((value.x, value.y, value.width, value.height)),
        "{what}: the field sits over the value alone"
    );
    assert!(value.x > 0, "{what}");
    let cell = (value.x - 1, value.y);
    assert!(
        app.is_text_hit(cell.0, cell.1),
        "{what}: the label is a text hit"
    );
    assert!(
        matches!(
            app.hits.at(cell.0, cell.1),
            Some(HitId::InputLabel(_) | HitId::Field(_))
        ),
        "{what}: the label is not the value: {:?}",
        app.hits.at(cell.0, cell.1)
    );
    cell
}

/// A tap on a field's label is a tap on the field (a phone's keyboard opens for it, as
/// for the value), and leaves its caret where it was, in every popup with labelled
/// fields.
#[test]
fn a_tap_on_a_fields_label_focuses_the_field_and_keeps_its_caret() {
    use crate::input::MouseButton;

    let mut checked = Vec::new();
    for case in cases() {
        let (mut app, _commands) = demo();
        (case.setup)(&mut app);
        let Some(Target::Line(LineTarget::Input(target))) = app.text_target() else {
            continue;
        };
        draw_at(&mut app, 110, 50);
        let what = case.label;
        if app
            .hits
            .rect_of(crate::ui::hit::HitId::Input(target))
            .is_none()
        {
            // The fixture's popup does not draw this field (the settings' edit row
            // is checked below).
            continue;
        }
        let cell = label_cell_of(&app, target, what);
        let before = app.text_focus().expect(what);
        press(&mut app, MouseButton::Left, cell);
        let after = app.text_focus().unwrap_or_else(|| panic!("{what}: gone"));
        assert_eq!(
            (after.kind(), after.label(), after.text(), after.cursor()),
            (
                before.kind(),
                before.label(),
                before.text(),
                before.cursor()
            ),
            "{what}: a tap on the label"
        );
        assert!(after.focused(), "{what}");
        checked.push(name(target));
    }

    // The room info's rows that are typed into, with the details they are drawn from:
    // the topic while it is changed, and the filter of the members.
    let (mut app, _commands) = demo();
    {
        let info = info(&mut app);
        info.details = Some(RoomDetails {
            name: "Room".into(),
            topic: "old".into(),
            can_rename: true,
            can_set_topic: true,
            members: vec![crate::matrix::RoomMember::default()],
            ..RoomDetails::default()
        });
        info.on_top = OnTop::Field(InfoRow::Topic, LineEdit::from("old"));
    }
    draw_at(&mut app, 110, 50);
    let cell = label_cell_of(&app, InputTarget::InfoEdit(InfoRow::Topic), "Change topic");
    press(&mut app, MouseButton::Left, cell);
    assert_eq!(app.text_focus().expect("still typing").cursor(), 3);
    checked.push("InfoEdit");
    let (mut app, _commands) = demo();
    info(&mut app).details = Some(RoomDetails {
        name: "Room".into(),
        members: vec![crate::matrix::RoomMember::default()],
        ..RoomDetails::default()
    });
    draw_at(&mut app, 110, 50);
    let cell = label_cell_of(&app, InputTarget::InfoFilter, "Members filter");
    press(&mut app, MouseButton::Left, cell);
    assert_eq!(app.text_focus().expect("the filter").label(), "Filter");
    checked.push("InfoFilter");

    // The settings' text row while it is edited.
    let (mut app, _commands) = demo();
    let mut menu = SettingsMenu::select_on(
        crate::modal::Setting::DownloadDir,
        false,
        crate::platform::Platform::Terminal,
    );
    menu.editing = Some(LineEdit::from("~/Down"));
    app.modal = Some(Modal::Settings(menu));
    draw_at(&mut app, 110, 50);
    let cell = label_cell_of(&app, InputTarget::DownloadDir, "Download folder");
    press(&mut app, MouseButton::Left, cell);
    assert_eq!(app.text_focus().expect("still typing").cursor(), 6);
    checked.push("DownloadDir");

    let checked: BTreeSet<_> = checked.into_iter().collect();
    for target in [
        "Login",
        "Recovery",
        "EmojiQuery",
        "PaletteQuery",
        "NewField",
        "InfoEdit",
        "InfoFilter",
        "VerifyPassword",
        "IgnoredFilter",
        "ReportReason",
        "ReasonConfirm",
        "BanReason",
        "Devices",
        "OwnProfileName",
        "OwnProfileAvatar",
        "RoomSettingEncrypt",
        "RoomSettingAvatar",
        "RoomSettingAlias",
        "PollQuestion",
        "PollAnswer",
        "StickerFilter",
        "ThreadsFilter",
        "Keyword",
        "Reminder",
        "DownloadDir",
    ] {
        assert!(
            checked.contains(target),
            "{target} not checked: {checked:?}"
        );
    }
}

/// The label of another field of the same popup moves the focus there and keeps what
/// that field had: the caret too.
#[test]
fn a_tap_on_the_label_of_another_field_moves_the_focus_there() {
    use crate::input::MouseButton;
    use crate::ui::hit::HitId;

    let click_label = |app: &mut App, target: InputTarget| {
        let rect = app
            .hits
            .rect_of(HitId::InputLabel(target))
            .unwrap_or_else(|| panic!("no label for {}", name(target)));
        press(app, MouseButton::Left, (rect.x, rect.y));
    };

    // "Create a room": Name focused, then the label of Topic, and back.
    let (mut app, _commands) = demo();
    {
        let popup = new_popup(&mut app, NewStage::Create);
        let _ = popup.name.set_text("hello", 5);
        let _ = popup.topic.set_text("world", 3);
        popup.focus = NewPopup::NAME;
    }
    draw_at(&mut app, 110, 50);
    click_label(&mut app, InputTarget::NewField(NewPopup::TOPIC));
    let focus = app.text_focus().expect("Topic");
    assert_eq!((focus.label(), focus.cursor()), ("Topic", 3));
    draw_at(&mut app, 110, 50);
    click_label(&mut app, InputTarget::NewField(NewPopup::NAME));
    let focus = app.text_focus().expect("Name");
    assert_eq!(
        (focus.label(), focus.text(), focus.cursor()),
        ("Name", "hello", 5)
    );

    // The poll: the question, then an answer's label; the answer's remove mark is
    // not its label.
    let (mut app, _commands) = demo();
    poll_form(&mut app, PollFormSlot::Question);
    if let Some(Modal::PollForm(form)) = &mut app.modal {
        let _ = form.answers[1].set_text("pizza", 2);
    }
    draw_at(&mut app, 110, 50);
    click_label(&mut app, InputTarget::PollAnswer(1));
    let focus = app.text_focus().expect("Answer 2");
    assert_eq!(
        (focus.label(), focus.text(), focus.cursor()),
        ("Answer", "pizza", 2)
    );
    draw_at(&mut app, 110, 50);
    let label = app
        .hits
        .rect_of(HitId::InputLabel(InputTarget::PollAnswer(0)));
    if let (Some(label), Some(remove)) = (label, app.hits.rect_of(HitId::PollFormRemove(0))) {
        assert!(!label.intersects(remove), "the remove mark is not a label");
    }
    click_label(&mut app, InputTarget::PollQuestion);
    let focus = app.text_focus().expect("Question");
    assert_eq!(focus.label(), "Question");

    // The key export: from the file to the passphrase.
    let (mut app, _commands) = demo();
    let mut form = ExportForm::new(Path::new("keys.txt"));
    form.focus = 0;
    app.modal = keys(KeysStage::Export(form));
    if let Some(Modal::Keys(popup)) = &mut app.modal
        && let KeysStage::Export(form) = &mut popup.stage
        && let Some(field) = form.field_mut(1)
    {
        let _ = field.set_text("secret-words", 6);
    }
    draw_at(&mut app, 110, 50);
    click_label(&mut app, InputTarget::Devices(1));
    let focus = app.text_focus().expect("the passphrase");
    assert_eq!(focus.cursor(), 6);
    assert!(matches!(focus.kind(), TextKind::Secret { .. }));

    // Your profile: from the Save button to the display name.
    let (mut app, _commands) = demo();
    own_profile(&mut app, OwnProfilePopup::SAVE_NAME);
    assert!(app.text_focus().is_none());
    draw_at(&mut app, 110, 50);
    click_label(&mut app, InputTarget::OwnProfileName);
    let focus = app.text_focus().expect("the display name");
    assert_eq!((focus.label(), focus.text()), ("Display name", "Me"));

    // The reminder: from a preset to the typed time. Typing anywhere in this form
    // types a time, so its field has the text focus all along; the label selects the
    // typed row and keeps the caret.
    let (mut app, _commands) = demo();
    let mut form = RemindForm::new(
        "!room:example.org".into(),
        "$event:example.org".into(),
        false,
    );
    form.select(0);
    let _ = form.input.set_text("tomorrow", 3);
    app.modal = Some(Modal::Saved(SavedPopup::form(form)));
    draw_at(&mut app, 110, 50);
    click_label(&mut app, InputTarget::Reminder);
    let Some(Modal::Saved(popup)) = &app.modal else {
        panic!("the reminder form");
    };
    let SavedStage::Remind(form) = &popup.stage else {
        panic!("the reminder form");
    };
    assert_eq!(form.selected, RemindForm::TYPED);
    let focus = app.text_focus().expect("the typed time");
    assert_eq!((focus.text(), focus.cursor()), ("tomorrow", 3));

    // The recovery key keeps its caret.
    let (mut app, _commands) = demo();
    app.modal = Some(Modal::Recovery(RecoveryForm {
        key: secret("EsTcabcd"),
        ..RecoveryForm::default()
    }));
    if let Some(Modal::Recovery(form)) = &mut app.modal {
        let _ = form.key.set_text("EsTcabcd", 4);
    }
    draw_at(&mut app, 110, 50);
    click_label(&mut app, InputTarget::Recovery);
    assert_eq!(app.text_focus().expect("the key").cursor(), 4);
}

#[test]
fn is_text_hit_identifies_inputs_and_composer_not_rooms_or_messages() {
    use crate::ui::hit::HitId;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let (mut app, _commands) = demo();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();

    let mut saw_composer = false;
    let mut saw_filter = false;
    let mut saw_room = false;
    let mut saw_message = false;
    for row in 0..30u16 {
        for col in 0..100u16 {
            match app.hits.at(col, row) {
                Some(HitId::ComposerText | HitId::Pane(Pane::Composer)) => {
                    assert!(app.is_text_hit(col, row));
                    saw_composer = true;
                }
                Some(HitId::RoomFilter) => {
                    assert!(app.is_text_hit(col, row));
                    saw_filter = true;
                }
                Some(HitId::Room(_)) => {
                    assert!(!app.is_text_hit(col, row));
                    saw_room = true;
                }
                Some(HitId::Message(_)) => {
                    assert!(!app.is_text_hit(col, row));
                    saw_message = true;
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_composer && saw_filter && saw_room && saw_message,
        "composer={saw_composer} filter={saw_filter} room={saw_room} message={saw_message}"
    );

    app.modal = Some(Modal::Login(login(0)));
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let mut saw_login_input = false;
    for row in 0..30u16 {
        for col in 0..100u16 {
            if matches!(
                app.hits.at(col, row),
                Some(HitId::Input(InputTarget::Login(_)))
            ) {
                assert!(app.is_text_hit(col, row));
                saw_login_input = true;
            }
        }
    }
    assert!(saw_login_input);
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

#[test]
fn active_text_and_cursor_matches_checks_text_and_caret_without_copying() {
    let (mut app, _commands) = demo();
    app.on_event(InputEvent::Edit {
        text: "hello world".to_owned(),
        cursor: 5,
    });
    assert!(app.active_text_and_cursor_matches("hello world", 5));
    assert!(!app.active_text_and_cursor_matches("hello world", 11));
    assert!(!app.active_text_and_cursor_matches("hello", 5));

    app.perform(Action::Search);
    app.on_event(InputEvent::Edit {
        text: "rust".to_owned(),
        cursor: 2,
    });
    assert!(app.active_text_and_cursor_matches("rust", 2));
    assert!(!app.active_text_and_cursor_matches("rust", 4));
    assert!(!app.active_text_and_cursor_matches("other", 2));
}

#[test]
fn a_shell_is_told_the_room_filter_and_the_emoji_search_from_other_fields() {
    let (mut app, _commands) = demo();
    let place = |app: &App| app.text_focus().map(|focus| focus.place());
    app.set_focus(Pane::Composer);
    assert_eq!(place(&app), Some(TextPlace::Other));
    app.set_focus(Pane::Sidebar);
    assert_eq!(place(&app), Some(TextPlace::RoomList));
    app.set_focus(Pane::Composer);
    app.perform(Action::OpenPalette);
    assert_eq!(place(&app), Some(TextPlace::Other));
    app.close_modal();
    app.perform(Action::OpenEmoji);
    assert_eq!(place(&app), Some(TextPlace::EmojiSearch));
}

#[test]
fn the_keys_are_the_room_lists_again_when_its_filter_is_emptied() {
    let (mut app, _commands) = demo();
    let place = |app: &App| app.text_focus().map(|focus| focus.place());
    let press = |app: &mut App, code| {
        app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    };
    let edit = |app: &mut App, text: &str| {
        app.on_event(InputEvent::Edit {
            text: text.to_owned(),
            cursor: text.len(),
        });
    };
    app.set_focus(Pane::Sidebar);
    for opened in [false, true] {
        if opened {
            app.perform(Action::FocusRoomFilter);
            assert_eq!(place(&app), Some(TextPlace::RoomFilter));
        }
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(place(&app), Some(TextPlace::RoomFilter));
        press(&mut app, KeyCode::Backspace);
        assert_eq!(place(&app), Some(TextPlace::RoomList));
        app.on_event(InputEvent::Paste("e".to_owned()));
        assert_eq!(place(&app), Some(TextPlace::RoomFilter));
        press(&mut app, KeyCode::Esc);
        assert_eq!(place(&app), Some(TextPlace::RoomList));
        edit(&mut app, "é");
        assert_eq!(place(&app), Some(TextPlace::RoomFilter));
        edit(&mut app, "");
        assert_eq!(place(&app), Some(TextPlace::RoomList));
        // A phone keeps its keyboard open all the same.
        assert!(app.text_focus().unwrap().auto_focus());
    }
    // Opened, and given up with Escape where there is no chat to go back to.
    app.perform(Action::CloseChat);
    assert_eq!(place(&app), Some(TextPlace::RoomList));
    app.perform(Action::FocusRoomFilter);
    assert_eq!(place(&app), Some(TextPlace::RoomFilter));
    press(&mut app, KeyCode::Esc);
    assert_eq!(place(&app), Some(TextPlace::RoomList));
}

#[test]
fn room_filter_auto_focus_tracks_explicit_activation() {
    use crate::input::{MouseButton, MouseEvent, MouseEventKind};
    use crate::ui::hit::HitId;

    let click = |app: &mut App, x: u16, y: u16| {
        app.on_event(InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }));
    };
    let room_filter_focus = |app: &App| {
        let focus = app.text_focus().expect("RoomFilter focus");
        assert_eq!(focus.label(), "Filter rooms");
        focus
    };

    // Action::FocusRoomFilter ("Find a room") activates auto_focus both with an open
    // chat and when chat_closed == true.
    let (mut app, _commands) = demo();
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::FocusRoomFilter);
    assert!(app.room_filter_active());
    assert!(room_filter_focus(&app).auto_focus());

    app.perform(Action::CloseChat);
    assert!(app.chat_closed);
    assert!(!app.room_filter_active());
    assert!(!room_filter_focus(&app).auto_focus());

    app.perform(Action::FocusRoomFilter);
    assert!(app.chat_closed);
    assert!(app.room_filter_active());
    assert!(room_filter_focus(&app).auto_focus());

    // Passive entry via Action::Focus(Pane::Sidebar) clears auto_focus.
    app.perform(Action::Focus(Pane::Sidebar));
    assert!(!app.room_filter_active());
    assert!(!room_filter_focus(&app).auto_focus());

    // Opening a room and switching to Composer clears it; passive Focus(Sidebar)
    // on an open chat stays false.
    app.open_room(0);
    assert!(!app.chat_closed);
    assert!(!app.room_filter_active());
    app.perform(Action::FocusRoomFilter);
    assert!(app.room_filter_active());
    app.open_room(0);
    assert!(!app.room_filter_active());
    app.perform(Action::FocusRoomFilter);
    assert!(app.room_filter_active());
    app.set_focus(Pane::Composer);
    assert!(!app.room_filter_active());
    app.perform(Action::Focus(Pane::Sidebar));
    assert!(!app.room_filter_active());
    assert!(!room_filter_focus(&app).auto_focus());

    // Clicking HitId::RoomFilter activates it; clicking empty HitId::Pane(Sidebar)
    // clears it.
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| crate::ui::draw(frame, &mut app))
        .unwrap();
    let filter_rect = app.hits.rect_of(HitId::RoomFilter).expect("RoomFilter hit");
    let empty_sidebar = (0..30u16)
        .flat_map(|row| (0..100u16).map(move |col| (col, row)))
        .find(|&(col, row)| app.hits.at(col, row) == Some(HitId::Pane(Pane::Sidebar)))
        .expect("empty sidebar pane hit");
    click(&mut app, filter_rect.x, filter_rect.y);
    assert!(app.room_filter_active());
    assert!(room_filter_focus(&app).auto_focus());
    click(&mut app, empty_sidebar.0, empty_sidebar.1);
    assert!(!app.room_filter_active());
    assert!(!room_filter_focus(&app).auto_focus());

    // ShellCommand::FocusText, InputEvent::Edit, key typing, and paste on RoomFilter
    // activate auto_focus.
    app.on_event(InputEvent::Shell(ShellCommand::FocusText));
    assert!(app.room_filter_active());
    assert!(room_filter_focus(&app).auto_focus());
    assert!(app.clear_room_filter_active());
    assert!(!app.clear_room_filter_active());
    assert!(!room_filter_focus(&app).auto_focus());

    app.on_event(InputEvent::Edit {
        text: "de".to_owned(),
        cursor: 2,
    });
    assert!(app.room_filter_active());
    assert!(room_filter_focus(&app).auto_focus());

    assert!(app.clear_room_filter_active());
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::NONE,
    )));
    assert!(app.room_filter_active());
    assert!(room_filter_focus(&app).auto_focus());

    assert!(app.clear_room_filter_active());
    app.on_event(InputEvent::Paste("ig".to_owned()));
    assert!(app.room_filter_active());
    assert!(room_filter_focus(&app).auto_focus());

    // Opening Palette over an active RoomFilter and closing with Esc preserves
    // auto_focus == true; over a passive RoomFilter it stays false.
    app.perform(Action::OpenPalette);
    assert!(matches!(app.modal, Some(Modal::Palette(_))));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    assert!(app.modal.is_none());
    assert!(app.room_filter_active());
    assert!(room_filter_focus(&app).auto_focus());

    // Opening Search ("Find in room") over an active RoomFilter and closing with Esc
    // preserves auto_focus == true.
    app.perform(Action::Search);
    assert!(matches!(app.modal, Some(Modal::Search(_))));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    assert!(app.modal.is_none());
    assert!(app.room_filter_active());
    assert!(room_filter_focus(&app).auto_focus());

    // Passive RoomFilter (CloseChat) through Palette -> Esc stays auto_focus == false.
    app.perform(Action::CloseChat);
    assert!(!app.room_filter_active());
    app.perform(Action::OpenPalette);
    assert!(matches!(app.modal, Some(Modal::Palette(_))));
    app.on_event(InputEvent::Key(KeyEvent::new(
        KeyCode::Esc,
        KeyModifiers::NONE,
    )));
    assert!(app.modal.is_none());
    assert!(!app.room_filter_active());
    assert!(!room_filter_focus(&app).auto_focus());

    // reset_session clears filter_active.
    app.perform(Action::FocusRoomFilter);
    assert!(app.room_filter_active());
    app.reset_session();
    assert!(!app.room_filter_active());
}

#[test]
fn is_text_hit_matches_poll_add_answer_only() {
    let mut app = App::demo();
    let form = crate::modal::PollFormPopup::create("!room:example.org".into(), "");
    let slots = form.slots();
    let add_idx = slots
        .iter()
        .position(|slot| *slot == crate::modal::PollFormSlot::AddAnswer)
        .expect("AddAnswer slot");
    let kind_idx = slots
        .iter()
        .position(|slot| *slot == crate::modal::PollFormSlot::Kind)
        .expect("Kind slot");
    let submit_idx = slots
        .iter()
        .position(|slot| *slot == crate::modal::PollFormSlot::Submit)
        .expect("Submit slot");
    let cancel_idx = slots
        .iter()
        .position(|slot| *slot == crate::modal::PollFormSlot::Cancel)
        .expect("Cancel slot");
    app.modal = Some(Modal::PollForm(form));
    app.hits.clear();
    app.hits.add(
        ratatui::layout::Rect::new(0, 0, 12, 1),
        crate::ui::hit::HitId::PollFormSlot(add_idx),
    );
    app.hits.add(
        ratatui::layout::Rect::new(0, 1, 12, 1),
        crate::ui::hit::HitId::PollFormSlot(kind_idx),
    );
    app.hits.add(
        ratatui::layout::Rect::new(0, 2, 12, 1),
        crate::ui::hit::HitId::PollFormSlot(submit_idx),
    );
    app.hits.add(
        ratatui::layout::Rect::new(0, 3, 12, 1),
        crate::ui::hit::HitId::PollFormSlot(cancel_idx),
    );
    assert!(app.is_text_hit(2, 0));
    assert!(!app.is_text_hit(2, 1));
    assert!(!app.is_text_hit(2, 2));
    assert!(!app.is_text_hit(2, 3));
}

#[test]
fn auto_focus_enabled_only_for_keyboard_first_and_inline_edit_targets() {
    // Composer and Sidebar room filter never auto-focus.
    let (mut app, _commands) = demo();
    app.focus = Pane::Composer;
    assert!(!app.text_focus().unwrap().auto_focus());
    app.focus = Pane::Sidebar;
    assert!(!app.text_focus().unwrap().auto_focus());

    // Search and GlobalSearch auto-focus.
    app.focus = Pane::Timeline;
    app.screen = ratatui::layout::Rect::new(0, 0, 100, 30);
    app.perform(Action::Search);
    assert!(app.text_focus().unwrap().auto_focus());
    app.modal = Some(Modal::GlobalSearch(
        crate::app::global_search::GlobalSearch::new(1),
    ));
    assert!(app.text_focus().unwrap().auto_focus());

    // InfoEdit and DownloadDir auto-focus.
    let (mut app, _commands) = demo();
    info(&mut app).on_top = OnTop::Field(InfoRow::Topic, LineEdit::from("old"));
    assert!(app.text_focus().unwrap().auto_focus());

    let (mut app, _commands) = demo();
    let mut menu = SettingsMenu::select_on(
        crate::modal::Setting::DownloadDir,
        false,
        crate::platform::Platform::Terminal,
    );
    menu.editing = Some(LineEdit::from("~/Down"));
    app.modal = Some(Modal::Settings(menu));
    assert!(app.text_focus().unwrap().auto_focus());

    // Check every case in `cases()`: PaletteQuery, SearchQuery, GlobalSearchQuery,
    // InfoEdit, and Settings DownloadDir auto-focus; Composer, Sidebar filter,
    // RoomInfo filter, Login, Recovery, Emoji, Verify, New, PollForm, etc. are false.
    for case in cases() {
        let (mut app, _commands) = demo();
        (case.setup)(&mut app);
        let focus = app.text_focus().unwrap_or_else(|| panic!("{}", case.label));
        let expected = matches!(
            &app.modal,
            Some(Modal::Palette(_) | Modal::Search(_) | Modal::GlobalSearch(_))
        ) || matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if menu.editing.is_some()
        ) || matches!(
            &app.modal,
            Some(Modal::RoomInfo(info)) if info.on_top.field().is_some()
        );
        assert_eq!(
            focus.auto_focus(),
            expected,
            "auto_focus mismatch for {}: {:?}",
            case.label,
            focus
        );
    }
}
