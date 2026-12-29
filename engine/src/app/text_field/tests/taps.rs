//! A tap on a text field, on its label or beside it: where the keys go then, where the caret is,
//! and on which cells a phone opens its keyboard.

use std::collections::BTreeSet;
use std::path::Path;

use crate::action::Pane;
use crate::app::App;
use crate::app::question::About;
use crate::app::text_field::tests::cases::{
    cases, info, keys, login, new_popup, own_profile, poll_form, secret,
};
use crate::app::text_field::tests::{demo, draw_at, edit, name, press, shell};
use crate::app::text_field::{LineTarget, Target, TextKind};
use crate::devices::{ExportForm, KeysStage};
use crate::input::ShellCommand;
use crate::lineedit::LineEdit;
use crate::manage::{Confirm, InfoRow, NewPopup, OnTop, Stage as NewStage};
use crate::matrix::RoomDetails;
use crate::modal::{Modal, PollFormSlot, RecoveryForm, SettingsMenu};
use crate::people::OwnProfilePopup;
use crate::saved::{RemindForm, SavedPopup, Stage as SavedStage};
use crate::ui::hit::{HitId, InputTarget};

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
