//! What comes of a key that stays down, told as a browser tells it: it is pressed, and then it
//! is held.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc::UnboundedReceiver;

use super::super::inventory::{extra_sweep_fixtures, fixtures};
use crate::action::{Action, Pane};
use crate::app::App;
use crate::devices::{KeysPopup, KeysStage};
use crate::files::{Picked, Source};
use crate::input::{InputEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crate::keymap::{Context, EditorStage, Keymap, Preset, parse_key};
use crate::lineedit::LineEdit;
use crate::manage::{InfoPopup, InfoRow};
use crate::matrix::{
    Change, ManageCmd, ManageEvent, MatrixCmd, MatrixEvent, MatrixHandle, NotifyLevel, RecoveryKey,
    RoomDetails, RoomImagePackInfo, RoomMember,
};
use crate::modal::{Modal, Setting, SettingKind, SettingsMenu};
use crate::model::RoomKind;
use crate::platform::Platform;
use crate::recovery::ShownKey;
use crate::time::given::GivenClock;
use crate::ui;
use crate::ui::rows_in_view::none;

/// How often a key that is held comes again here.
const TIMES: usize = 5;

/// The app in a browser with an account, and time that stands still.
struct Browser {
    app: App,
    commands: UnboundedReceiver<MatrixCmd>,
    _clock: GivenClock,
}

impl Browser {
    fn new() -> Self {
        let clock = GivenClock::start();
        let (handle, commands) = MatrixHandle::for_test();
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.is_demo = false;
        app.matrix = Some(handle);
        app.user_id = Some("@me:example.org".into());
        let mut browser = Self {
            app,
            commands,
            _clock: clock,
        };
        browser.shown();
        browser
    }

    /// With this window open, as the inventory opens it.
    fn with(window: &str) -> Self {
        let mut browser = Self::new();
        let window = fixtures()
            .into_iter()
            .chain(extra_sweep_fixtures())
            .find(|fixture| fixture.name == window)
            .unwrap();
        (window.setup)(&mut browser.app);
        browser.shown();
        browser
    }

    /// In this pane, with a message highlighted.
    fn at(pane: Pane) -> Self {
        let mut browser = Self::new();
        browser.app.timeline.selected = Some(2);
        browser.app.set_focus(pane);
        browser.shown();
        browser
    }

    fn shown(&mut self) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let app = &mut self.app;
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    /// The key is pressed, and comes again so many times.
    fn hold(&mut self, key: KeyEvent, times: usize) {
        self.app.on_event(InputEvent::Key(key));
        for _ in 0..times {
            self.again(key);
        }
    }

    fn again(&mut self, key: KeyEvent) {
        let kind = KeyEventKind::Repeat;
        self.shown();
        self.app.on_event(InputEvent::Key(KeyEvent { kind, ..key }));
    }

    /// What there is to see, and what the worker was asked for.
    fn outcome(&mut self) -> String {
        let mut outcome = self.shown();
        while let Ok(command) = self.commands.try_recv() {
            outcome.push_str(&command.describe());
        }
        outcome
    }
}

fn named(key: &str) -> KeyEvent {
    let (code, mods) = parse_key(Context::Timeline, key).unwrap();
    KeyEvent::new(code, mods)
}

/// Whether the same comes of `key` however long it is held.
fn once(browser: impl Fn() -> Browser, key: KeyEvent) -> bool {
    let after = |times| {
        let mut browser = browser();
        browser.hold(key, times);
        browser.outcome()
    };
    after(0) == after(TIMES)
}

#[test]
fn a_held_key_does_what_it_is_bound_to_once_unless_that_goes_on() {
    let mut wrong = Vec::new();
    for preset in Preset::ALL {
        for binding in Keymap::from_preset(preset).bindings() {
            if binding.action.goes_on_while_held() {
                continue;
            }
            let key = KeyEvent::new(binding.code, binding.mods);
            let panes: &[Pane] = match binding.context {
                Context::Global => &[Pane::Timeline, Pane::Sidebar, Pane::Composer],
                Context::Timeline => &[Pane::Timeline],
                Context::Sidebar => &[Pane::Sidebar],
                Context::Composer => &[Pane::Composer],
            };
            for &pane in panes {
                let start = || {
                    let mut browser = Browser::at(pane);
                    browser.app.keymap = Keymap::from_preset(preset);
                    browser
                };
                if !once(start, key) {
                    wrong.push(format!("{preset:?} {pane:?} {}", binding.label));
                }
            }
        }
    }
    none(&wrong);
}

#[test]
fn a_window_that_a_held_key_opened_stays_open() {
    for key in ["f1", "f2", "f4", "ctrl-p", "ctrl-f", "menu"] {
        for pane in [Pane::Timeline, Pane::Sidebar, Pane::Composer] {
            let mut browser = Browser::at(pane);
            let open = |browser: &Browser| browser.app.modal.is_some() || browser.app.help_open;
            // (Also where it comes an odd number of times.)
            for times in [TIMES, TIMES + 1] {
                browser.hold(named(key), times);
                assert!(open(&browser), "{key} in {pane:?}");
                browser.hold(named(key), times);
                assert!(!open(&browser), "{key} in {pane:?}, pressed again");
            }
        }
    }
}

#[test]
fn a_held_key_goes_on_through_messages_and_rooms_and_makes_lines() {
    let mut browser = Browser::at(Pane::Timeline);
    let last = browser.app.messages().len() - 1;
    browser.app.timeline.selected = Some(last);
    browser.hold(named("up"), 3);
    assert_eq!(browser.app.timeline.selected, Some(last - 4));

    let mut browser = Browser::at(Pane::Sidebar);
    let first = browser.app.sidebar.cursor;
    browser.hold(named("down"), 3);
    assert_eq!(browser.app.sidebar.cursor, first + 4);

    let mut browser = Browser::at(Pane::Composer);
    let room = browser.app.active;
    browser.hold(named("ctrl-down"), 1);
    let second = browser.app.active;
    assert_ne!(second, room);
    browser.hold(named("ctrl-up"), 0);
    assert!(![room, second].contains(&browser.app.active));

    browser.app.composer.set_text("one");
    browser.hold(named("shift-enter"), 2);
    assert_eq!(browser.app.composer.text(), "one\n\n\n");
}

/// The keys that a window has for itself, but for those that move, scroll or write there. What
/// they open or close is for another press, also where that takes letters.
#[test]
fn a_held_key_does_once_what_a_window_has_it_for() {
    let mut wrong = Vec::new();
    let keys = "a b c d e f g h i l m n o p q r s t u v w x y z ? / + - 1 2 \
                f1 f2 f3 f4 f5 insert menu esc ctrl-g ctrl-r ctrl-s alt-s alt-t alt-m";
    for window in fixtures().into_iter().chain(extra_sweep_fixtures()) {
        for key in keys.split_whitespace().map(named) {
            let start = || {
                let mut browser = Browser::new();
                (window.setup)(&mut browser.app);
                browser.shown();
                browser
            };
            let letter = matches!(key.code, KeyCode::Char(_)) && key.modifiers.is_empty();
            if letter && start().app.target_text().is_some() {
                continue;
            }
            if !once(start, key) {
                wrong.push(format!(
                    "{}: {:?} {:?}",
                    window.name, key.code, key.modifiers
                ));
            }
        }
    }
    none(&wrong);
}

/// What moves in a window, and what is typed there, goes as far as if the key were pressed as
/// often.
#[test]
fn a_held_key_goes_on_through_a_window_and_in_its_field() {
    let mut wrong = Vec::new();
    for window in fixtures().into_iter().chain(extra_sweep_fixtures()) {
        let start = || {
            let mut browser = Browser::new();
            (window.setup)(&mut browser.app);
            browser.shown();
            browser
        };
        // (There the first press is the key that was asked for.)
        if start().app.is_keybinds_capturing() {
            continue;
        }
        for name in ["down", "up", "pagedown", "pageup", "x", "backspace"] {
            let key = named(name);
            let field = start().app.target_text().is_some_and(|it| !it.1.is_empty());
            if matches!(name, "x" | "backspace") && !field {
                continue;
            }
            let mut held = start();
            held.hold(key, TIMES);
            let mut pressed = start();
            for _ in 0..=TIMES {
                pressed.hold(key, 0);
                pressed.shown();
            }
            if held.outcome() != pressed.outcome() {
                wrong.push(format!("{}: {name}", window.name));
            }
        }
    }
    none(&wrong);
}

#[test]
fn a_held_space_or_arrow_turns_a_switch_once_and_an_arrow_goes_on_through_a_choice() {
    let at = |setting| {
        let mut browser = Browser::new();
        let menu = SettingsMenu::select_on(setting, false, Platform::Browser);
        browser.app.modal = Some(Modal::Settings(menu));
        browser.shown();
        browser
    };
    let before = at(Setting::RoomPreviews).app.room_previews;
    for key in ["space", "left", "right"] {
        for times in [0, 1, 2] {
            let mut browser = at(Setting::RoomPreviews);
            browser.hold(named(key), times);
            assert_eq!(browser.app.room_previews, !before, "{key}, {times}");
        }
    }
    let theme = |times| {
        let mut browser = at(Setting::Theme);
        browser.hold(named("right"), times);
        browser.app.theme.name.clone()
    };
    assert_ne!(theme(0), theme(1));
    assert_ne!(theme(1), theme(2));
}

#[test]
fn a_text_goes_on_scrolling_by_every_key_that_scrolls_it() {
    let keys = "down up j k space pagedown pageup home end";
    for key in keys.split_whitespace().map(named) {
        for window in ["details source", "doctor", "crash note", "help overlay"] {
            let browser = Browser::with(window);
            let kind = KeyEventKind::Repeat;
            assert!(
                browser.app.goes_on(KeyEvent { kind, ..key }),
                "{window}: {:?}",
                key.code
            );
        }
    }
    let mut browser = Browser::with("help overlay");
    browser.hold(named("j"), 3);
    assert_eq!(browser.app.help_lines.scroll, 4);
}

#[test]
fn a_held_arrow_goes_on_from_the_message_box_through_the_messages() {
    let mut browser = Browser::at(Pane::Composer);
    browser.hold(named("up"), 3);
    assert_eq!(browser.app.focus, Pane::Timeline);
    let last = browser.app.messages().len() - 1;
    assert_eq!(browser.app.timeline.selected, Some(last - 3));
}

#[test]
fn a_held_backspace_deletes_a_text_and_leaves_the_files() {
    let mut browser = Browser::at(Pane::Composer);
    let file = |name: &str| {
        Picked::Read(Source::Bytes {
            name: name.to_owned(),
            mime: String::new(),
            data: b"text".as_slice().into(),
            video: None,
            small: None,
        })
    };
    browser.app.on_files(vec![file("a.txt"), file("b.txt")]);
    let files = |browser: &Browser| browser.app.attachments().len();
    assert_eq!(files(&browser), 2);
    browser.app.composer.set_text("one");
    browser.hold(named("backspace"), 9);
    assert_eq!(browser.app.composer.text(), "");
    assert_eq!(files(&browser), 2);
    browser.hold(named("backspace"), 9);
    assert_eq!(files(&browser), 1);
}

#[test]
fn a_held_ctrl_c_gives_an_edit_up_and_leaves_the_draft_that_comes_back() {
    let mut browser = Browser::at(Pane::Composer);
    browser.app.composer.set_text("a draft");
    let own = browser.app.messages().iter().rposition(|m| m.own);
    browser.app.timeline.selected = own;
    browser.app.set_focus(Pane::Timeline);
    browser.app.perform(Action::Edit);
    assert_ne!(browser.app.composer.text(), "a draft");
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    browser.hold(ctrl_c, 4);
    assert_eq!(browser.app.composer.text(), "a draft");
}

#[test]
fn the_key_editor_takes_a_key_that_is_pressed_and_not_one_that_is_still_down() {
    let mut browser = Browser::with("keybinds capture");
    let stage = |browser: &Browser| match &browser.app.modal {
        Some(Modal::Keybinds(editor)) => std::mem::discriminant(&editor.stage),
        other => panic!("{other:?}"),
    };
    let capture = std::mem::discriminant(&EditorStage::Capture);
    assert_eq!(stage(&browser), capture);
    let kind = KeyEventKind::Repeat;
    let key = named("down");
    let held = InputEvent::Key(KeyEvent { kind, ..key });
    browser.app.on_event(held);
    assert_eq!(stage(&browser), capture);
    browser.app.on_event(InputEvent::Key(key));
    assert_ne!(stage(&browser), capture);
}

/// The key that opens a field of the window it is in writes nothing there while it stays down.
/// (What it opens elsewhere: `a_held_key_does_once_what_a_window_has_it_for`.)
#[test]
fn a_held_key_that_opens_a_field_in_its_window_is_not_typed_there() {
    let terminal = || {
        let mut browser = Browser::new();
        browser.app.set_platform(Platform::Terminal);
        browser
    };
    let typed = Setting::ALL
        .into_iter()
        .filter(|setting| matches!(setting.kind(), SettingKind::Text(_)))
        .map(|setting| ("space", format!("{setting:?}"), Some(setting)));
    let key = ("s", "a recovery key".to_owned(), None);
    for (key, what, setting) in typed.chain([key]) {
        let start = || {
            let mut browser = terminal();
            browser.app.modal = Some(match setting {
                Some(setting) => {
                    let menu = SettingsMenu::select_on(setting, false, Platform::Terminal);
                    Modal::Settings(menu)
                }
                None => {
                    let key = RecoveryKey::new("EsTc abcd".to_owned());
                    Modal::Keys(Box::new(KeysPopup {
                        stage: KeysStage::Key(ShownKey::new(key, false, false)),
                        focus: None,
                    }))
                }
            });
            browser.shown();
            browser
        };
        let field = |browser: &Browser| {
            let text = browser.app.target_text().map(|it| it.1.to_owned());
            text.unwrap_or_else(|| panic!("{what}: no field"))
        };
        assert!(start().app.target_text().is_none(), "{what}");
        let mut pressed = start();
        pressed.hold(named(key), 0);
        let mut held = start();
        held.hold(named(key), TIMES);
        assert_eq!(field(&held), field(&pressed), "{what}");
        // Pressed again, it is meant for the field.
        held.hold(named(key), 1);
        let letter = if key == "space" { " " } else { key };
        assert_eq!(
            field(&held),
            format!("{}{}", field(&pressed), letter.repeat(2)),
            "{what}"
        );
    }
}

/// The arrows are for some rows of Room info also while something stands in its field: each
/// press is a change that is sent.
#[test]
fn a_held_arrow_changes_a_row_of_room_info_once_whatever_stands_in_its_field() {
    let at = |row: InfoRow, filter: &str| {
        let mut browser = Browser::new();
        let mut info = InfoPopup::new("!room:example.org", "Room", RoomKind::Room);
        info.set_details(RoomDetails {
            notify: Some(NotifyLevel::All),
            image_packs: vec![RoomImagePackInfo {
                state_key: "cats".into(),
                name: "Cats".into(),
                emojis: 1,
                stickers: 0,
                is_enabled_globally: false,
            }],
            members: vec![RoomMember {
                user_id: "@bob:example.org".into(),
                name: "Bob".into(),
                ..RoomMember::default()
            }],
            ..RoomDetails::default()
        });
        info.filter = LineEdit::from(filter);
        info.select(row);
        browser.app.modal = Some(Modal::RoomInfo(Box::new(info)));
        browser.shown();
        browser
    };
    let mut wrong = Vec::new();
    for row in [
        InfoRow::Notify,
        InfoRow::ImagePack(0),
        InfoRow::SettingsToggle,
    ] {
        for filter in ["", "bob"] {
            for key in ["left", "right"].map(named) {
                if !once(|| at(row, filter), key) {
                    wrong.push(format!("{row:?} {filter:?} {:?}", key.code));
                }
            }
        }
    }
    none(&wrong);
    // Also where the server answers before the key comes again.
    let mut browser = at(InfoRow::Notify, "bob");
    browser.hold(named("right"), 0);
    let mut sent = 0;
    for _ in 0..TIMES {
        while let Ok(command) = browser.commands.try_recv() {
            if let MatrixCmd::Manage(ManageCmd::SetNotify { room_id, .. }) = command {
                sent += 1;
                let done = ManageEvent::Done {
                    room_id,
                    change: Change::Notify,
                    result: Ok(()),
                };
                browser.app.on_matrix(MatrixEvent::Manage(done));
            }
        }
        browser.again(named("right"));
    }
    assert_eq!(sent, 1);
    // On a member they go through what is typed.
    let mut browser = at(InfoRow::Member(0), "bob");
    browser.hold(named("left"), 1);
    browser.hold(named("backspace"), 0);
    assert_eq!(browser.app.target_text().map(|it| it.1), Some("ob"));
}

mod every_window;
