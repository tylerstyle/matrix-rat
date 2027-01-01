pub(super) mod cases;
mod every_window;
mod submit;
mod taps;

use std::collections::BTreeSet;

use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::input::InputEvent;
use crate::manage::{InfoRow, OnTop};
use crate::matrix::{MatrixCmd, MatrixHandle};
use crate::modal::SettingsMenu;
use cases::{cases, info, login};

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
fn auto_focus_enabled_only_for_keyboard_first_and_inline_edit_targets() {
    // The composer does not by having the keys alone (`writing/tests.rs`), the room filter neither.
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
    // InfoEdit, Settings DownloadDir and the first message of a new chat (what is typed goes
    // on in it) auto-focus; Composer, Sidebar filter, RoomInfo filter, Login, Recovery, Emoji,
    // Verify, the other fields of New, PollForm, etc. are false.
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
        ) || matches!(
            &app.modal,
            Some(Modal::New(popup)) if popup.takes_message()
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
