//! Tests for [`Platform::Browser`] vs [`Platform::Terminal`]: hidden actions,
//! tap targets, hidden and reworded settings, doctor / `NothingHere`, ignored
//! terminal-only config fields, and greyed Keys export/import.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::ruma::events::room::MediaSource;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use super::question::About;
use super::{App, OsRequest};
use crate::action::{Action, Dir, Pane};
use crate::audio;
use crate::audio::recorder::Tool;
use crate::config::{Config, PhoneEnter};
use crate::devices::{Click, KeysStage};
use crate::doctor::Report;
use crate::input::{
    InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crate::keymap::{ACTIONS, Context, Keymap};
use crate::matrix::{MatrixHandle, Notice, SecretStoreMode, SyncStatus};
use crate::menu::{self, Run};
use crate::modal::{LoginForm, Modal, Setting};
use crate::model::{
    Attachment, AudioMeta, ImageInfo, ImageSource, ItemRef, MediaKind, MediaRef, Message, MsgKind,
    Room, RoomKind, SendState,
};
use crate::notes::{NoteKind, NoteState};
use crate::notify::{NotificationPermission, NotifyIcon, NotifyMode};
use crate::palette::{Palette, Target};
use crate::platform::{Apps, BROWSER_HIDDEN_ACTIONS, BROWSER_KEYS_UNAVAILABLE, Platform};
use crate::probes::{NothingHere, Probes};
use crate::storage::{Key, MemStorage, Storage};
use crate::theme::{ColorScheme, Role, Theme};
use crate::ui;
use crate::ui::Mic;
use crate::ui::hit::HitId;

fn render(app: &mut App, width: u16, height: u16) -> (Terminal<TestBackend>, String) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    let text = format!("{}", terminal.backend());
    (terminal, text)
}

fn click(app: &mut App, col: u16, row: u16) {
    app.on_event(InputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }));
}

fn key(app: &mut App, code: KeyCode) {
    app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
}

/// The settings that only one of the two apps has.
fn of_only(apps: Apps) -> Vec<Setting> {
    let all = Setting::ALL.into_iter();
    let found: Vec<_> = all.filter(|setting| setting.apps() == apps).collect();
    assert!(!found.is_empty(), "{apps:?}");
    found
}

fn voice_message(id: &str) -> Message {
    let key = format!("mxc://example.org/{id}");
    let source = MediaSource::Plain(key.clone().into());
    Message {
        id: id.into(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "alice".into(),
        sender_id: Some("@alice:example.org".into()),
        time: "10:00".into(),
        day: "Today".into(),
        body: "▶ Voice message · 0:12".into(),
        state: SendState::Sent,
        file: Some(Attachment {
            key,
            name: "voice.ogg".into(),
            kind: MediaKind::Voice,
            size: Some(12_000),
            source: Box::new(source),
            audio: Some(Arc::new(AudioMeta {
                duration: Some(Duration::from_secs(12)),
                waveform: Vec::new(),
                mime: Some("audio/ogg".into()),
            })),
            mime: None,
            gif_loop: false,
        }),
        ..Message::default()
    }
}

fn picture_message(id: &str) -> Message {
    let key = format!("mxc://example.org/{id}");
    let source = MediaSource::Plain(key.clone().into());
    Message {
        id: id.into(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "alice".into(),
        sender_id: Some("@alice:example.org".into()),
        time: "10:01".into(),
        day: "Today".into(),
        body: "🖼 cat.png".into(),
        state: SendState::Sent,
        image: Some(ImageInfo {
            key,
            name: "cat.png".into(),
            caption: None,
            dimensions: Some((100, 100)),
            size: Some(2048),
            mime: None,
            sticker: false,
            blurhash: None,
            animated: None,
            source: ImageSource::Matrix(Box::new(MediaRef {
                full: source,
                thumbnail: None,
            })),
        }),
        ..Message::default()
    }
}

fn text_message(id: &str, body: &str) -> Message {
    Message {
        id: id.into(),
        item: Some(ItemRef::Event(format!("${id}"))),
        sender: "alice".into(),
        sender_id: Some("@alice:example.org".into()),
        time: "10:02".into(),
        day: "Today".into(),
        body: body.into(),
        state: SendState::Sent,
        kind: MsgKind::Text,
        ..Message::default()
    }
}

/// Connected app with every optional terminal capability enabled (player, recorder,
/// transcriber, translator, summary command) so every hidden action would otherwise
/// be offered in menus, palette, help and key list.
fn rich_app(platform: Platform) -> App {
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.sync = Some(SyncStatus::Synced);
    app.user_id = Some("@you:example.org".into());

    let mut room = Room::new("!room:example.org", "general", RoomKind::Room);
    room.unread = 3;
    room.messages = vec![
        voice_message("v1"),
        picture_message("p1"),
        text_message("t1", "Guten Morgen"),
    ];
    app.rooms = vec![room];
    app.active = 0;

    app.set_test_player(audio::Kind::Mpv, PathBuf::from("/nonexistent"));
    app.set_test_recorder(
        Tool::new(PathBuf::from("/bin/true"), Vec::new()),
        Tool::new(PathBuf::from("/bin/true"), Vec::new()),
    );
    app.set_test_notes(PathBuf::from("/nonexistent"), true);
    app.collect.command = Ok(crate::catchup::Command::for_test(
        PathBuf::from("/bin/true"),
        Vec::new(),
    ));
    // Give both voice and text messages finished notes so TranscribeAgain and
    // TranslateAgain appear on Terminal.
    app.notes.notes.set_from(
        "$v1",
        NoteKind::Transcript,
        NoteState::Done("hello".into()),
        0,
    );
    app.notes.notes.set_from(
        "$t1",
        NoteKind::Translation,
        NoteState::Done("Good morning".into()),
        0,
    );

    app.set_platform(platform);
    if platform.is_browser() {
        // As the web shell does at its start: its page plays every kind.
        app.set_audio_formats(audio::Formats::ALL);
        app.set_video_formats(crate::video::Formats::ALL);
    }
    app
}

#[test]
fn hidden_actions_absent_from_palette_help_menus_and_key_list_in_browser() {
    // --- 1. Command palette ---
    // Bind `TranscribeAgain` and `TranslateAgain` (unbound in DEFAULT) so all 15
    // palette-eligible hidden actions are present on Terminal and proven absent on Browser.
    let mut term_app = rich_app(Platform::Terminal);
    let mut web_app = rich_app(Platform::Browser);
    for app in [&mut term_app, &mut web_app] {
        app.keymap.apply_rebind(
            Context::Timeline,
            Action::TranscribeAgain,
            KeyCode::F(9),
            KeyModifiers::NONE,
        );
        app.keymap.apply_rebind(
            Context::Timeline,
            Action::TranslateAgain,
            KeyCode::F(10),
            KeyModifiers::NONE,
        );
    }

    let term_palette = Palette::open(term_app.palette_context());
    let web_palette = Palette::open(web_app.palette_context());

    let palette_actions = |palette: &Palette| -> Vec<Action> {
        palette
            .entries
            .iter()
            .filter_map(|e| match e.target {
                Target::Action(action) => Some(action),
                Target::Room(_) | Target::Space(_) | Target::Theme(_) => None,
            })
            .collect()
    };
    let term_pal_actions = palette_actions(&term_palette);
    let web_pal_actions = palette_actions(&web_palette);

    for &action in &BROWSER_HIDDEN_ACTIONS {
        assert!(
            !web_pal_actions.contains(&action),
            "hidden action {action:?} leaked into Browser palette"
        );
        // `SeekAudio` is skipped from the palette on both platforms (cursor/seek stepping).
        if !matches!(action, Action::SeekAudio(_)) {
            assert!(
                term_pal_actions.contains(&action),
                "expected {action:?} in Terminal palette"
            );
        }
    }

    // --- 2. Help overlay ---
    // Bind any hidden action that has no default binding (e.g. TranscribeAgain,
    // TranslateAgain, CatchUp) so the test proves all 17 are present on Terminal
    // and absent on Browser, derived directly from what `ui::help::sections()` draws.
    let mut all_bound = Keymap::default();
    let extra_keys = [
        (Context::Timeline, Action::TranscribeAgain, KeyCode::F(9)),
        (Context::Timeline, Action::TranslateAgain, KeyCode::F(10)),
        (Context::Global, Action::CatchUp, KeyCode::F(11)),
    ];
    for (ctx, action, code) in extra_keys {
        all_bound.apply_rebind(ctx, action, code, KeyModifiers::NONE);
    }

    let theme = Theme::builtin(crate::theme::DEFAULT_THEME).unwrap();
    let help_descriptions = |platform: Platform| -> Vec<String> {
        ui::help::sections(&theme, &all_bound, platform)
            .into_iter()
            .flat_map(|(_, lines)| lines.into_iter().skip(1))
            .map(|line| line.spans[1].content.to_string())
            .collect()
    };
    let term_help_descs = help_descriptions(Platform::Terminal);
    let web_help_descs = help_descriptions(Platform::Browser);
    for &action in &BROWSER_HIDDEN_ACTIONS {
        let desc = all_bound
            .bindings()
            .iter()
            .find(|b| b.action == action)
            .unwrap_or_else(|| panic!("expected binding for {action:?}"))
            .description;
        assert!(
            term_help_descs.iter().any(|d| d == desc),
            "expected {action:?} ({desc:?}) in Terminal help"
        );
        assert!(
            !web_help_descs.iter().any(|d| d == desc),
            "hidden action {action:?} ({desc:?}) leaked into Browser help"
        );
    }

    // L1: empty contexts keep their heading on Terminal (unchanged terminal behaviour).
    let mut empty_sidebar = Keymap::default();
    let sidebar_actions: Vec<Action> = empty_sidebar
        .bindings()
        .iter()
        .filter(|b| b.context == Context::Sidebar)
        .map(|b| b.action)
        .collect();
    for action in sidebar_actions {
        empty_sidebar
            .unbind_action(Context::Sidebar, action)
            .unwrap();
    }
    let empty_sections = ui::help::sections(&theme, &empty_sidebar, Platform::Terminal);
    assert!(
        empty_sections
            .iter()
            .any(|(ctx, lines)| *ctx == Context::Sidebar && lines.len() == 1),
        "empty context heading should stay on Terminal"
    );

    // Also render the actual help overlay and check that Quit ("Ctrl-Q") and
    // SearchEverywhere ("Search all rooms") show on Terminal and vanish on Browser.
    let mut term_help = rich_app(Platform::Terminal);
    term_help.help_open = true;
    let (_, term_screen) = render(&mut term_help, 120, 60);
    assert!(term_screen.contains("Search all rooms"), "{term_screen}");
    assert!(
        term_screen.contains("Suspend to the shell"),
        "{term_screen}"
    );

    let mut web_help = rich_app(Platform::Browser);
    web_help.help_open = true;
    let (_, web_screen) = render(&mut web_help, 120, 60);
    assert!(!web_screen.contains("Search all rooms"), "{web_screen}");
    assert!(!web_screen.contains("Suspend to the shell"), "{web_screen}");

    // --- 3. Context menus ---
    let menu_actions_for = |platform: Platform| -> Vec<Action> {
        let mut actions = Vec::new();
        // Voice message (PlayAudio, Transcribe, TranscribeAgain)
        let mut app = rich_app(platform);
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(0);
        app.open_menu_by_key();
        if let Some(Modal::Menu(menu)) = &app.modal {
            actions.extend(menu.items.iter().filter_map(|i| match i.run {
                Some(Run::Do(a)) => Some(a),
                _ => None,
            }));
        }
        // Picture message (OpenExternal)
        let mut app = rich_app(platform);
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(1);
        app.open_menu_by_key();
        if let Some(Modal::Menu(menu)) = &app.modal {
            actions.extend(menu.items.iter().filter_map(|i| match i.run {
                Some(Run::Do(a)) => Some(a),
                _ => None,
            }));
        }
        // Text message (Translate, TranslateAgain)
        let mut app = rich_app(platform);
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(2);
        app.open_menu_by_key();
        if let Some(Modal::Menu(menu)) = &app.modal {
            actions.extend(menu.items.iter().filter_map(|i| match i.run {
                Some(Run::Do(a)) => Some(a),
                _ => None,
            }));
        }
        // Room menu (CatchUp)
        let mut app = rich_app(platform);
        app.set_focus(Pane::Sidebar);
        app.open_menu_by_key();
        if let Some(Modal::Menu(menu)) = &app.modal {
            actions.extend(menu.items.iter().filter_map(|i| match i.run {
                Some(Run::Do(a)) => Some(a),
                _ => None,
            }));
        }
        // Composer menu (RecordVoice)
        let mut app = rich_app(platform);
        app.set_focus(Pane::Composer);
        app.open_menu_by_key();
        if let Some(Modal::Menu(menu)) = &app.modal {
            actions.extend(menu.items.iter().filter_map(|i| match i.run {
                Some(Run::Do(a)) => Some(a),
                _ => None,
            }));
        }
        actions
    };

    let term_menu_actions = menu_actions_for(Platform::Terminal);
    let web_menu_actions = menu_actions_for(Platform::Browser);
    for expected in [
        Action::PlayAudio,
        Action::Transcribe,
        Action::TranscribeAgain,
        Action::Translate,
        Action::TranslateAgain,
        Action::OpenExternal,
        Action::CatchUp,
        Action::RecordVoice,
    ] {
        assert!(
            term_menu_actions.contains(&expected),
            "expected {expected:?} in Terminal menus"
        );
    }
    for &action in &BROWSER_HIDDEN_ACTIONS {
        assert!(
            !web_menu_actions.contains(&action),
            "hidden action {action:?} leaked into Browser menus"
        );
    }
    // Directly verify `menu::filter_for_platform` filters every one of the 17 actions.
    let mut synthetic: Vec<menu::Item> = BROWSER_HIDDEN_ACTIONS
        .iter()
        .map(|&action| menu::Item {
            label: "x".into(),
            hint: String::new(),
            run: Some(Run::Do(action)),
            confirm: None,
        })
        .collect();
    let mut term_synth = synthetic.clone();
    menu::filter_for_platform(&mut term_synth, Platform::Terminal);
    assert_eq!(term_synth.len(), BROWSER_HIDDEN_ACTIONS.len());
    menu::filter_for_platform(&mut synthetic, Platform::Browser);
    assert!(synthetic.is_empty());

    // --- 4. Key-bindings editor (key list) ---
    let mut term_keys = rich_app(Platform::Terminal);
    term_keys.perform(Action::Setting(Setting::Keys));
    let Some(Modal::Keybinds(term_editor)) = &term_keys.modal else {
        panic!("Terminal keybinds editor did not open");
    };
    let mut web_keys = rich_app(Platform::Browser);
    web_keys.perform(Action::Setting(Setting::Keys));
    let Some(Modal::Keybinds(web_editor)) = &web_keys.modal else {
        panic!("Browser keybinds editor did not open");
    };

    for &action in &BROWSER_HIDDEN_ACTIONS {
        assert!(
            term_editor.rows().iter().any(|r| r.action == action),
            "expected {action:?} in Terminal key list"
        );
        assert!(
            !web_editor.rows().iter().any(|r| r.action == action),
            "hidden action {action:?} leaked into Browser key list"
        );
    }

    // --- 5. Pressing a bound key for every hidden action on Browser is a no-op ---
    for &action in &BROWSER_HIDDEN_ACTIONS {
        let spec = ACTIONS
            .iter()
            .find(|s| s.action == action)
            .unwrap_or_else(|| panic!("missing ACTIONS spec for {action:?}"));
        let mut app = rich_app(Platform::Browser);
        match spec.default_context {
            Context::Global | Context::Composer => app.set_focus(Pane::Composer),
            Context::Sidebar => app.set_focus(Pane::Sidebar),
            Context::Timeline => {
                app.set_focus(Pane::Timeline);
                app.timeline.selected = Some(match action {
                    Action::OpenExternal => 1,
                    Action::Translate | Action::TranslateAgain => 2,
                    _ => 0,
                });
            }
        }
        app.keymap.apply_rebind(
            spec.default_context,
            action,
            KeyCode::F(12),
            KeyModifiers::NONE,
        );
        let _ = app.take_os_requests();
        app.toast = None;

        key(&mut app, KeyCode::F(12));

        assert!(!app.should_quit(), "{action:?} should not quit");
        assert!(!app.suspend_requested, "{action:?} should not suspend");
        assert!(app.modal.is_none(), "{action:?} opened a modal");
        assert!(
            app.take_os_requests().is_empty(),
            "{action:?} emitted an OS request"
        );
        assert!(
            app.toast.is_none(),
            "{action:?} showed a toast: {:?}",
            app.toast
        );
        assert!(
            app.take_audio_start().is_none(),
            "{action:?} started audio playback"
        );
        assert!(
            app.take_record_start().is_none(),
            "{action:?} started recording"
        );
        assert!(
            app.take_editor_request().is_none(),
            "{action:?} requested external editor"
        );
        assert!(
            app.take_paste_request().is_none(),
            "{action:?} requested paste picture"
        );
        assert!(
            app.take_note_starts().is_empty(),
            "{action:?} started a note command"
        );
        assert!(
            app.take_summary_start().is_none(),
            "{action:?} started a summary command"
        );

        // Direct `perform` returns before setting `dirty` (also catches actions
        // like PauseAudio/SeekAudio that have no visible effect when idle).
        app.dirty = false;
        app.perform(action);
        assert!(!app.dirty, "{action:?} dirtied app on Browser");
    }

    // Direct `perform` for `SeekAudio` also stays a no-op with no side effects.
    let mut app = rich_app(Platform::Browser);
    app.toast = None;
    for dir in [Dir::Left, Dir::Right] {
        app.perform(Action::SeekAudio(dir));
        assert!(app.modal.is_none());
        assert!(app.toast.is_none());
        assert!(app.take_os_requests().is_empty());
        assert!(app.take_audio_start().is_none());
    }
}

#[test]
fn hidden_settings_absent_and_three_rows_reworded_in_browser() {
    let mut term_app = App::demo();
    term_app.theme_dark = Some("rat-dark".into());
    term_app.theme_light = Some("rat-light".into());
    term_app.perform(Action::OpenSettings);
    let Some(Modal::Settings(term_menu)) = term_app.modal.clone() else {
        panic!("Terminal settings did not open");
    };

    let mut web_app = App::demo();
    web_app.notify_mode = NotifyMode::Terminal;
    web_app.theme_dark = Some("rat-dark".into());
    web_app.theme_light = Some("rat-light".into());
    web_app.set_platform(Platform::Browser);
    // `terminal` notification mode is normalized to `auto` on Browser.
    assert_eq!(web_app.notify_mode, NotifyMode::Auto);
    assert_eq!(web_app.setting_value(Setting::Notifications), "browser");

    web_app.perform(Action::OpenSettings);
    let Some(Modal::Settings(web_menu)) = web_app.modal.clone() else {
        panic!("Browser settings did not open");
    };

    // The settings of the terminal alone: absent in Browser, present in Terminal.
    for setting in of_only(Apps::OnlyTerminal) {
        assert!(
            term_menu.shows(setting),
            "expected {setting:?} in Terminal settings"
        );
        assert!(
            !web_menu.shows(setting),
            "hidden setting {setting:?} leaked into Browser settings"
        );
    }
    // Also absent from the Browser command palette.
    let web_palette = Palette::open(web_app.palette_context());
    for setting in of_only(Apps::OnlyTerminal) {
        assert!(
            !web_palette
                .entries
                .iter()
                .any(|e| e.target == Target::Action(Action::Setting(setting))),
            "hidden setting {setting:?} leaked into Browser palette"
        );
    }

    // Render Browser settings tall enough to show every row: "Behaviour" heading
    // survives even though Mouse is hidden, and "Allow notifications" is shown.
    let (_, web_screen) = render(&mut web_app, 90, 45);
    assert!(web_screen.contains("Behaviour"), "{web_screen}");
    assert!(web_screen.contains("Allow notifications"), "{web_screen}");
    for setting in of_only(Apps::OnlyTerminal) {
        assert!(
            !web_screen.contains(setting.label()),
            "hidden setting label {:?} appeared in Browser settings:\n{web_screen}",
            setting.label()
        );
    }

    // Terminal settings must NOT show "Allow notifications".
    let (_, term_screen) = render(&mut term_app, 90, 50);
    assert!(
        !term_screen.contains("Allow notifications"),
        "{term_screen}"
    );

    // Clicking "Allow notifications" in Browser emits RequestNotificationPermission
    // and keeps notifications enabled (never `terminal`).
    let notif_index = Setting::ALL
        .iter()
        .position(|&s| s == Setting::Notifications)
        .unwrap();
    let allow_rect = web_app
        .hits
        .rect_of(HitId::Setting(notif_index, 1))
        .expect("Allow notifications button hit target");
    click(&mut web_app, allow_rect.x, allow_rect.y);
    assert_eq!(
        web_app.take_os_requests(),
        vec![OsRequest::RequestNotificationPermission]
    );
    assert_eq!(web_app.notify_mode, NotifyMode::Auto);

    // Toggling off and back on emits RequestNotificationPermission only when turning on.
    let row_rect = web_app
        .hits
        .rect_of(HitId::Setting(notif_index, 0))
        .expect("Notifications row hit target");
    click(&mut web_app, row_rect.x, row_rect.y);
    assert_eq!(web_app.notify_mode, NotifyMode::Off);
    assert_eq!(web_app.setting_value(Setting::Notifications), "off");
    assert!(web_app.take_os_requests().is_empty());

    click(&mut web_app, row_rect.x, row_rect.y);
    assert_eq!(web_app.notify_mode, NotifyMode::Auto);
    assert_eq!(
        web_app.take_os_requests(),
        vec![OsRequest::RequestNotificationPermission]
    );

    // Phone width (~48 cols, and narrowest 45 cols): the Allow button still renders
    // with its short label and remains clickable.
    for phone_width in [48u16, 45u16] {
        let (_, phone_screen) = render(&mut web_app, phone_width, 45);
        assert!(
            phone_screen.contains("Allow"),
            "Allow button vanished at {phone_width} cols:\n{phone_screen}"
        );
        let phone_allow = web_app
            .hits
            .rect_of(HitId::Setting(notif_index, 1))
            .unwrap_or_else(|| panic!("Allow button hit target missing at {phone_width} cols"));
        click(&mut web_app, phone_allow.x, phone_allow.y);
        assert_eq!(
            web_app.take_os_requests(),
            vec![OsRequest::RequestNotificationPermission],
            "Allow click at {phone_width} cols"
        );
    }

    // Three reworded rows' hints, plus KeyBackup without file wording.
    assert!(
        Setting::Notifications
            .hint_for(Platform::Browser)
            .contains("Needs this page open")
    );
    assert!(
        !Setting::Notifications
            .hint_for(Platform::Browser)
            .contains("1.2")
    );
    assert!(
        Setting::WindowTitle
            .hint_for(Platform::Browser)
            .contains("tab's title")
    );
    assert!(
        Setting::WindowTitle
            .hint_for(Platform::Terminal)
            .contains("terminal's title")
    );
    assert!(
        Setting::Doctor
            .hint_for(Platform::Browser)
            .contains("Grid size")
    );
    assert!(
        !Setting::Doctor
            .hint_for(Platform::Browser)
            .contains("Terminal")
    );
    assert!(
        !Setting::Doctor
            .hint_for(Platform::Browser)
            .contains("Browser size")
    );
    assert!(
        !Setting::KeyBackup
            .hint_for(Platform::Browser)
            .contains("file")
    );
    assert!(
        Setting::KeyBackup
            .hint_for(Platform::Terminal)
            .contains("file")
    );

    // Doctor report from NothingHere and from a Browser App uses browser wording
    // with zero spurious Missing items.
    let nothing_report = Report::new(&NothingHere.environment());
    assert_eq!(nothing_report.missing(), 0);
    let nothing_text = nothing_report.as_text();
    assert!(nothing_text.contains("Browser"), "{nothing_text}");
    assert!(
        nothing_text.contains("the browser's storage"),
        "{nothing_text}"
    );
    assert!(nothing_text.contains("not drawn yet"), "{nothing_text}");
    for forbidden in [
        "TERM",
        "xdg-open",
        "mpv",
        "not run in a terminal",
        "session bus",
        "secret_store = file",
    ] {
        assert!(
            !nothing_text.contains(forbidden),
            "terminal wording {forbidden:?} leaked into NothingHere report:\n{nothing_text}"
        );
    }

    let browser_report = Report::new(&web_app.doctor_facts());
    assert_eq!(browser_report.missing(), 0);
    let browser_text = browser_report.as_text();
    assert!(browser_text.contains("Browser"), "{browser_text}");
    assert!(
        browser_text.contains("browser (while the app is open)"),
        "{browser_text}"
    );
    assert!(!browser_text.contains("xdg-open"), "{browser_text}");
}

#[test]
fn four_config_fields_without_a_row_are_read_and_ignored_in_browser() {
    let toml = r#"
        notification_icon = "outline"
        notification_click_command = "raise-terminal --title chat"
        images = "halfblocks"
        secret_store = "keyring"
        mouse = false
        search_history = true
        notifications = "terminal"
    "#;
    let config = Config::parse(toml).expect("valid config");
    assert!(
        config.ignored.is_empty(),
        "unexpected ignored settings: {:?}",
        config.ignored
    );
    assert_eq!(config.secret_store, SecretStoreMode::Keyring);

    let mut app = App::new_in_scheme(
        &config,
        Box::new(MemStorage::default()),
        Box::new(NothingHere),
        None,
        ColorScheme::Dark,
    );
    app.set_platform(Platform::Browser);

    // Mouse forced on, search history forced off, terminal notifications normalized,
    // and `notify_auto` set to Desktop so `auto` resolves icons like `desktop`.
    assert!(app.mouse_on());
    assert!(!app.search_history);
    assert_eq!(app.notify_mode, NotifyMode::Auto);
    assert_eq!(app.notify_auto, NotifyMode::Desktop);

    // Under `NotifyMode::Auto` on Browser, notices resolve desktop tile/avatar icons
    // (not `NotifyIcon::Generic`).
    let notice = |app: &App| Notice {
        room_id: app.rooms[0].id.clone(),
        room: app.rooms[0].name.clone(),
        sender: "alice".into(),
        body: "hi".into(),
        highlight: true,
        thread: None,
    };
    // Nothing is shown before the browser has allowed notifications.
    let waiting = notice(&app);
    app.pending_notices.push(waiting);
    assert!(app.take_notices_with_icons().items.is_empty());
    app.on_notification_permission(NotificationPermission::Granted);
    let waiting = notice(&app);
    app.pending_notices.push(waiting);
    let ready = app.take_notices_with_icons();
    assert_eq!(ready.items.len(), 1);
    assert!(
        !matches!(ready.items[0].1, NotifyIcon::Generic),
        "auto notifications on Browser should resolve desktop icons"
    );

    // Clicking a notification raises the window with an empty command (the shell
    // command from config is ignored in the browser).
    let room_id = app.rooms[0].id.clone();
    app.on_notice_click(&room_id, None);
    assert_eq!(
        app.take_os_requests(),
        vec![OsRequest::RaiseWindow(String::new())]
    );

    // Doctor report on Browser ignores `images` and `secret_store`.
    let report = Report::new(&app.doctor_facts()).as_text();
    assert!(!report.contains("halfblocks"), "{report}");
    assert!(!report.contains("keyring"), "{report}");
    assert!(report.contains("Pictures: coloured blocks"), "{report}");
    assert_eq!(
        app.images.graphics,
        crate::images::Graphics::halfblocks(),
        "Browser always uses half-block fallback protocol regardless of config.images"
    );
    assert!(
        !app.images.browser_pictures(),
        "images = \"halfblocks\" disables real <canvas> pictures in browser"
    );
}

#[test]
fn browser_platform_enables_halfblock_pictures_and_disables_kitty() {
    let mut app = App::demo();
    app.images = crate::images::ImageStore::new(crate::images::testing::kitty());
    assert!(app.images.is_kitty());

    app.set_platform(Platform::Browser);
    assert!(!app.images.is_kitty());
    assert_eq!(app.images.graphics, crate::images::Graphics::halfblocks());
    assert!(app.images.enabled());
    assert!(app.images.browser_pictures());
    assert!(app.images.browser_emotes());
    assert!(app.images.emote_pictures());
}

#[test]
fn keys_popup_greys_export_and_import_with_reason_in_browser() {
    let mut app = rich_app(Platform::Browser);
    app.perform(Action::Setting(Setting::KeyBackup));
    assert!(matches!(app.modal, Some(Modal::Keys(_))));

    let (terminal, screen) = render(&mut app, 90, 30);
    assert!(screen.contains("Export keys…"), "{screen}");
    assert!(screen.contains("Import keys…"), "{screen}");
    // The reason wraps across lines inside the 70-column dialog; collapse frame
    // borders and whitespace to verify the exact sentence.
    let collapsed: String = screen
        .replace(['"', '│'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(collapsed.contains(BROWSER_KEYS_UNAVAILABLE), "{screen}");
    assert!(
        !collapsed.contains("keys: Not available"),
        "Keys popup body should not have two colons:\n{screen}"
    );
    assert!(!screen.contains("e export"), "{screen}");

    // Export and Import buttons are drawn with muted (greyed) foreground style.
    let export_rect = app
        .hits
        .rect_of(HitId::Do(Action::Devices(Click::Export)))
        .expect("Export keys button");
    let import_rect = app
        .hits
        .rect_of(HitId::Do(Action::Devices(Click::Import)))
        .expect("Import keys button");
    let muted_fg = app.theme.style(Role::Muted).fg;
    assert_eq!(
        Some(
            terminal
                .backend()
                .buffer()
                .cell((export_rect.x + 1, export_rect.y))
                .unwrap()
                .fg
        ),
        muted_fg
    );
    assert_eq!(
        Some(
            terminal
                .backend()
                .buffer()
                .cell((import_rect.x + 1, import_rect.y))
                .unwrap()
                .fg
        ),
        muted_fg
    );

    // Clicking or pressing `e`/`i` refuses with the reason and stays on Status.
    click(&mut app, export_rect.x, export_rect.y);
    assert!(matches!(
        app.modal,
        Some(Modal::Keys(ref k)) if matches!(k.stage, KeysStage::Status)
    ));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some(BROWSER_KEYS_UNAVAILABLE)
    );

    app.toast = None;
    key(&mut app, KeyCode::Char('i'));
    assert!(matches!(
        app.modal,
        Some(Modal::Keys(ref k)) if matches!(k.stage, KeysStage::Status)
    ));
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some(BROWSER_KEYS_UNAVAILABLE)
    );

    // Tab skips Export and Import in Browser: RecoveryKey, Catch, Cancel.
    key(&mut app, KeyCode::Tab);
    let Some(Modal::Keys(ref k)) = app.modal else {
        panic!("Keys modal unexpectedly closed on first Tab");
    };
    assert_eq!(k.focused(app.verify.security), Click::RecoveryKey);
    key(&mut app, KeyCode::Tab);
    let Some(Modal::Keys(ref k)) = app.modal else {
        panic!("Keys modal unexpectedly closed on second Tab");
    };
    assert_eq!(k.focused(app.verify.security), Click::Catch);
    key(&mut app, KeyCode::Tab);
    let Some(Modal::Keys(ref k)) = app.modal else {
        panic!("Keys modal unexpectedly closed on third Tab");
    };
    assert_eq!(k.focused(app.verify.security), Click::Cancel);

    // In Browser palette, Export and Import are present but disabled with reason.
    let palette = Palette::open(app.palette_context());
    for click in [Click::Export, Click::Import] {
        let entry = palette
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::Devices(click)))
            .expect("key file entry in palette");
        assert!(!entry.enabled);
        assert!(
            entry
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("not available in the browser"))
        );
    }

    // On Terminal, Tab reaches Export (3rd Tab) and `e` opens ExportForm as before.
    let mut term_app = rich_app(Platform::Terminal);
    term_app.perform(Action::Setting(Setting::KeyBackup));
    key(&mut term_app, KeyCode::Tab);
    let Some(Modal::Keys(ref k)) = term_app.modal else {
        panic!("Terminal Keys modal unexpectedly closed on first Tab");
    };
    assert_eq!(k.focused(term_app.verify.security), Click::RecoveryKey);
    key(&mut term_app, KeyCode::Tab);
    key(&mut term_app, KeyCode::Tab);
    let Some(Modal::Keys(ref k)) = term_app.modal else {
        panic!("Terminal Keys modal unexpectedly closed on third Tab");
    };
    assert_eq!(k.focused(term_app.verify.security), Click::Export);
    key(&mut term_app, KeyCode::Char('e'));
    assert!(matches!(
        term_app.modal,
        Some(Modal::Keys(ref k)) if matches!(k.stage, KeysStage::Export(_))
    ));
}

#[test]
fn browser_hides_note_and_voice_play_targets_and_shows_play_media_note() {
    // --- PlayMedia stays drawn; tapping a voice message's plays it in the page ---
    let mut web = rich_app(Platform::Browser);
    web.set_focus(Pane::Timeline);
    web.timeline.selected = Some(0);
    let (_, screen) = render(&mut web, 100, 30);
    assert!(screen.contains("▶"), "{screen}");
    let play_rect = web
        .hits
        .rect_of(HitId::PlayMedia(0))
        .expect("PlayMedia badge stays in Browser");
    web.take_os_requests();
    click(&mut web, play_rect.x, play_rect.y);
    assert!(web.toast.is_none(), "{:?}", web.toast);
    assert!(
        web.take_os_requests()
            .contains(&OsRequest::UnlockAudio { voice: true })
    );
    assert!(web.audio_caps().active);
    // Clicking a video in the browser opens the video overlay, stops active audio, and
    // unlocks the `<video>` element inside the gesture.
    let mut video = picture_message("vid");
    let key = "mxc://example.org/vid-clip".to_owned();
    video.file = Some(Attachment {
        source: Box::new(MediaSource::Plain(key.clone().into())),
        key,
        name: "clip.mp4".into(),
        kind: MediaKind::Video,
        size: Some(1024),
        audio: None,
        mime: Some("video/mp4".into()),
        gif_loop: false,
    });
    web.rooms[0].messages.push(video);
    web.take_os_requests();
    web.click_image(3);
    assert!(web.toast.is_none(), "{:?}", web.toast);
    assert!(web.video_open());
    assert!(!web.audio_caps().active);
    assert!(web.take_os_requests().contains(&OsRequest::UnlockVideo));
    web.close_video();

    // --- NoteButton (transcribe / translate) drawn on Terminal, absent on Browser ---
    let has_note_button = |app: &App| -> bool {
        (0..30u16)
            .flat_map(|r| (0..100u16).map(move |c| (c, r)))
            .any(|(c, r)| matches!(app.hits.at(c, r), Some(HitId::NoteButton(_, _))))
    };

    let mut term = rich_app(Platform::Terminal);
    term.set_focus(Pane::Timeline);
    term.timeline.selected = Some(2);
    let _ = render(&mut term, 100, 30);
    assert!(
        has_note_button(&term),
        "expected NoteButton hits on Terminal"
    );

    let mut web = rich_app(Platform::Browser);
    web.set_focus(Pane::Timeline);
    web.timeline.selected = Some(2);
    let _ = render(&mut web, 100, 30);
    assert!(
        !has_note_button(&web),
        "NoteButton hits must not be drawn on Browser"
    );

    // --- Mic button hidden on Browser, Idle on Terminal ---
    assert_eq!(term.mic_button(), Mic::Idle);
    assert_eq!(web.mic_button(), Mic::Hidden);

    // --- Waiting voice AttachmentPlay (▶) drawn on Terminal, absent on Browser ---
    let mut voice_app = App::demo();
    let dir = std::env::temp_dir().join(format!(
        "matrix-rat-browser-platform-voice-{}",
        std::process::id()
    ));
    let temp = audio::TempAudio::voice(&dir, b"ogg").expect("temp voice file");
    let chosen = crate::upload::Chosen {
        source: temp.path().to_path_buf().into(),
        name: "Voice message".into(),
        size: 12_000,
    };
    let voice_note = crate::app::voice::VoiceNote::for_test(temp, Duration::from_secs(12));
    voice_app.attach.voices.push(voice_note);

    let draw_attach = |platform: Platform| -> (String, crate::ui::hit::HitMap) {
        let mut terminal = Terminal::new(TestBackend::new(40, 1)).unwrap();
        let mut hits = crate::ui::hit::HitMap::default();
        let files = [chosen.clone()];
        terminal
            .draw(|frame| {
                ui::attach::draw(
                    frame,
                    &files,
                    None,
                    &voice_app.attach,
                    &voice_app.audio,
                    platform,
                    false,
                    &voice_app.theme,
                    &mut hits,
                    Rect::new(0, 0, 40, 1),
                );
            })
            .unwrap();
        (format!("{}", terminal.backend()), hits)
    };

    let (term_chip, term_hits) = draw_attach(Platform::Terminal);
    assert!(term_chip.contains("▶"), "{term_chip}");
    assert!(term_hits.rect_of(HitId::AttachmentPlay(0)).is_some());
    assert!(term_hits.rect_of(HitId::Attachment(0)).is_some());

    let (web_chip, web_hits) = draw_attach(Platform::Browser);
    assert!(!web_chip.contains("▶"), "{web_chip}");
    assert!(web_hits.rect_of(HitId::AttachmentPlay(0)).is_none());
    assert!(web_hits.rect_of(HitId::Attachment(0)).is_some());

    drop(voice_app);
    let _ = std::fs::remove_dir(&dir);
}

#[test]
fn browser_hides_login_quit_catchup_completion_viewer_external_and_status_play() {
    // --- M1: Login footer omits Quit on Browser (idle and busy) ---
    for busy in [None, Some("Logging in…")] {
        let make_login = |platform: Platform| {
            let mut app = App::demo();
            app.set_platform(platform);
            let mut form = LoginForm::new(None);
            form.busy = busy.map(str::to_owned);
            app.modal = Some(Modal::Login(form));
            let (_, screen) = render(&mut app, 90, 25);
            screen
        };
        let term = make_login(Platform::Terminal);
        let web = make_login(Platform::Browser);
        assert!(term.contains("quit"), "expected quit on Terminal:\n{term}");
        assert!(
            !web.contains("quit"),
            "Quit should not appear in Browser login footer:\n{web}"
        );
        if busy.is_some() {
            assert!(web.contains("Esc cancel"), "{web}");
        } else {
            assert!(web.contains("Tab next · Enter continue"), "{web}");
        }
    }

    // --- M2: `/catchup` absent from slash-command completion on Browser ---
    let has_catchup = |platform: Platform, input: &str| -> bool {
        let mut app = rich_app(platform);
        app.set_focus(Pane::Composer);
        app.composer.set_text(input);
        app.sync_completion();
        app.complete
            .active
            .as_ref()
            .is_some_and(|c| c.items.iter().any(|i| i.primary == "/catchup"))
    };
    assert!(has_catchup(Platform::Terminal, "/"));
    assert!(has_catchup(Platform::Terminal, "/catch"));
    assert!(!has_catchup(Platform::Browser, "/"));
    assert!(!has_catchup(Platform::Browser, "/catch"));
    // Backstop refusal still triggers if typed manually in Browser.
    let mut web = rich_app(Platform::Browser);
    web.set_focus(Pane::Composer);
    web.composer.set_text("/catchup");
    web.perform(Action::Send);
    assert_eq!(
        web.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Catching up is not available in the browser")
    );

    // --- L2: Image viewer footer omits "system viewer" on Browser ---
    let img = picture_message("p2").image.unwrap();
    let mut term_viewer = rich_app(Platform::Terminal);
    term_viewer.images.open_viewer(&img);
    let (_, term_img) = render(&mut term_viewer, 80, 25);
    assert!(term_img.contains("system viewer"), "{term_img}");

    let mut web_viewer = rich_app(Platform::Browser);
    web_viewer.images.open_viewer(&img);
    let (_, web_img) = render(&mut web_viewer, 80, 25);
    assert!(!web_img.contains("system viewer"), "{web_img}");
    assert!(web_img.contains("Esc close"), "{web_img}");

    // --- L5 & N1: Status bar omits "play" (and does not fall through to "view" on
    // videos with a thumbnail) on Browser ---
    let video_with_thumbnail = |id: &str| {
        let mut msg = picture_message(id);
        let key = format!("mxc://example.org/{id}-vid");
        let source = MediaSource::Plain(key.clone().into());
        msg.body = "▶ clip.mp4".into();
        msg.file = Some(Attachment {
            key,
            name: "clip.mp4".into(),
            kind: MediaKind::Video,
            size: Some(1024 * 1024),
            source: Box::new(source),
            audio: None,
            mime: None,
            gif_loop: false,
        });
        msg
    };
    let status_bar_for_msg = |platform: Platform, msg: Message| {
        let mut app = App::demo();
        let mut room = Room::new("!room:example.org", "general", RoomKind::Room);
        room.messages = vec![msg];
        app.rooms = vec![room];
        app.active = 0;
        app.set_platform(platform);
        app.set_focus(Pane::Timeline);
        app.timeline.selected = Some(0);
        let (_, screen) = render(&mut app, 120, 30);
        screen.lines().last().unwrap_or("").to_owned()
    };
    // Voice message (no in-app player): "play" on Terminal, absent on Browser.
    let term_last = status_bar_for_msg(Platform::Terminal, voice_message("v2"));
    assert!(term_last.contains("play"), "{term_last}");
    let web_last = status_bar_for_msg(Platform::Browser, voice_message("v2"));
    assert!(!web_last.contains("play"), "{web_last}");
    // Video with a thumbnail: "play" (never "view") on Terminal and from
    // `timeline_open_hint` on Browser once the page registers its `<video>` element
    // (`draw_browser` intentionally omits per-message hints on the browser bottom bar).
    let vid_msg = video_with_thumbnail("vid1");
    let term_vid = status_bar_for_msg(Platform::Terminal, vid_msg.clone());
    assert!(term_vid.contains("play"), "{term_vid}");
    let web_no_vid = status_bar_for_msg(Platform::Browser, vid_msg);
    assert!(
        !web_no_vid.contains("play") && !web_no_vid.contains("view"),
        "browser bottom bar omits per-message hints:\n{web_no_vid}"
    );
    let mut web_vid_app = App::demo();
    let mut vid_room = Room::new("!room:example.org", "general", RoomKind::Room);
    vid_room.messages = vec![video_with_thumbnail("vid2")];
    web_vid_app.rooms = vec![vid_room];
    web_vid_app.active = 0;
    web_vid_app.set_platform(Platform::Browser);
    web_vid_app.set_focus(Pane::Timeline);
    web_vid_app.timeline.selected = Some(0);
    assert_eq!(
        crate::ui::timeline_open_hint(&web_vid_app, &web_vid_app.rooms[0].messages[0], false),
        None
    );
    web_vid_app.set_video_formats(crate::video::Formats::ALL);
    assert_eq!(
        crate::ui::timeline_open_hint(&web_vid_app, &web_vid_app.rooms[0].messages[0], false),
        Some("play")
    );
    let (_, web_vid_screen) = render(&mut web_vid_app, 120, 30);
    let web_vid = web_vid_screen.lines().last().unwrap_or("");
    assert!(
        !web_vid.contains("view"),
        "video with thumbnail must never show view in Browser:\n{web_vid}"
    );
}

#[test]
fn browser_on_key_omits_ctrl_c_quit_hint_and_does_not_swallow_popup_global_chords() {
    let ctrl = |c: char| InputEvent::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));

    // --- Ctrl-C on empty draft: Quit hint on Terminal, silent on Browser ---
    let mut term = App::demo();
    term.set_platform(Platform::Terminal);
    term.on_event(ctrl('c'));
    assert_eq!(
        term.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Press Ctrl-Q to quit")
    );

    let mut web = App::demo();
    web.set_platform(Platform::Browser);
    web.on_event(ctrl('c'));
    assert!(
        web.toast.is_none(),
        "Ctrl-C on empty draft must not suggest quitting in Browser: {:?}",
        web.toast
    );
    // Ctrl-C still clears a non-empty draft on Browser.
    web.composer.set_text("hello");
    web.on_event(ctrl('c'));
    assert!(web.composer.is_empty());
    assert!(web.toast.is_none());

    // --- Popup-global Quit/Suspend chords behind a modal ---
    // Bind Quit to Ctrl-U (which clears a LineEdit query inside a modal) so we can
    // prove Terminal intercepts it globally while Browser lets the modal handle it.
    let mut term_modal = App::demo();
    term_modal.set_platform(Platform::Terminal);
    term_modal.keymap.apply_rebind(
        Context::Global,
        Action::Quit,
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    );
    term_modal.perform(Action::OpenPalette);
    let Some(Modal::Palette(ref mut p)) = term_modal.modal else {
        panic!("palette did not open");
    };
    p.query.set("hello");
    term_modal.on_event(ctrl('u'));
    assert!(term_modal.should_quit());
    let Some(Modal::Palette(ref p)) = term_modal.modal else {
        panic!("palette closed unexpectedly");
    };
    assert_eq!(p.query.as_str(), "hello");

    let mut web_modal = App::demo();
    web_modal.set_platform(Platform::Browser);
    web_modal.keymap.apply_rebind(
        Context::Global,
        Action::Quit,
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    );
    web_modal.perform(Action::OpenPalette);
    let Some(Modal::Palette(ref mut p)) = web_modal.modal else {
        panic!("palette did not open");
    };
    p.query.set("hello");
    web_modal.on_event(ctrl('u'));
    assert!(!web_modal.should_quit());
    let Some(Modal::Palette(ref p)) = web_modal.modal else {
        panic!("palette closed unexpectedly");
    };
    assert_eq!(
        p.query.as_str(),
        "",
        "Ctrl-U bound to Quit must reach the modal instead of being swallowed on Browser"
    );

    // Same for Suspend (Ctrl-Z default) behind a modal, and Quit behind Help.
    let mut term_susp = App::demo();
    term_susp.set_platform(Platform::Terminal);
    term_susp.perform(Action::OpenSettings);
    term_susp.on_event(ctrl('z'));
    assert!(term_susp.suspend_requested);

    let mut web_susp = App::demo();
    web_susp.set_platform(Platform::Browser);
    web_susp.keymap.apply_rebind(
        Context::Global,
        Action::Suspend,
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    );
    web_susp.perform(Action::OpenPalette);
    let Some(Modal::Palette(ref mut p)) = web_susp.modal else {
        panic!("palette did not open");
    };
    p.query.set("keep");
    web_susp.on_event(ctrl('u'));
    assert!(!web_susp.suspend_requested);
    let Some(Modal::Palette(ref p)) = web_susp.modal else {
        panic!("palette closed unexpectedly");
    };
    assert_eq!(
        p.query.as_str(),
        "",
        "Ctrl-U bound to Suspend must reach the modal instead of being swallowed on Browser"
    );

    // Behind the help overlay: Quit bound to `Ctrl-Enter` (any Enter closes Help) quits on
    // Terminal, and falls through to close Help on Browser.
    let (code, mods) = (KeyCode::Enter, KeyModifiers::CONTROL);
    for platform in [Platform::Terminal, Platform::Browser] {
        let mut app = App::demo();
        app.set_platform(platform);
        app.keymap
            .apply_rebind(Context::Global, Action::Quit, code, mods);
        app.help_open = true;
        app.on_event(InputEvent::Key(KeyEvent::new(code, mods)));
        assert_eq!(app.should_quit(), !platform.is_browser());
        assert_eq!(app.help_open, !platform.is_browser());
    }
}

/// A login by the browser in the browser: the page goes to the account service
/// (`Navigate`, its address not shown), only while the login is under way: one given up
/// (Esc) does not leave the page. In the terminal the address opens in the desktop's
/// browser and is shown, as before.
#[test]
fn browser_login_navigates_only_while_under_way_and_logout_reloads_in_the_browser() {
    use crate::matrix::{MatrixCmd, MatrixEvent};
    let url = "https://account.example.org/authorize?client_id=x";
    for platform in [Platform::Browser, Platform::Terminal] {
        let mut app = App::demo();
        app.set_platform(platform);
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let _ = app.take_os_requests();
        app.perform(Action::LoginBrowser);
        assert!(matches!(
            commands.try_recv(),
            Ok(MatrixCmd::LoginBrowser { .. })
        ));
        app.on_matrix(MatrixEvent::BrowserLoginUrl(url.to_owned()));
        let requests = app.take_os_requests();
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("the login screen is gone");
        };
        if platform.is_browser() {
            assert_eq!(requests, [OsRequest::Navigate(url.to_owned())]);
            assert!(form.browser_url.is_none());
            assert_eq!(form.busy.as_deref(), Some("Going to the login page…"));
            assert_eq!(format!("{:?}", requests[0]), "Navigate");
            // Esc before the address came: the login is given up, and the page stays.
            key(&mut app, KeyCode::Esc);
            assert!(matches!(commands.try_recv(), Ok(MatrixCmd::CancelLogin)));
            app.on_matrix(MatrixEvent::BrowserLoginUrl(url.to_owned()));
            assert!(app.take_os_requests().is_empty());
        } else {
            assert_eq!(requests, [OsRequest::Open(url.to_owned())]);
            assert_eq!(form.browser_url.as_deref(), Some(url));
        }

        // Logged out: the browser reloads the page (its start deletes the stores).
        app.on_matrix(MatrixEvent::LoggedOut);
        let reload = app.take_os_requests().contains(&OsRequest::Reload);
        assert_eq!(reload, platform.is_browser(), "{platform:?}");
        assert_eq!(format!("{:?}", OsRequest::Reload), "Reload");
    }
}

/// A login by the browser that came back to the page's start without a session: the
/// login screen shows the homeserver typed for it again, and a login that starts again
/// by itself (`invalid_client`) is under way at once, so its address is followed.
#[test]
fn a_login_by_the_browser_that_came_back_fills_the_login_screen() {
    use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.matrix = Some(MatrixHandle::for_test().0);
    app.on_matrix(MatrixEvent::NeedLogin {
        reason: Some("The login was not completed (access_denied); try again here.".to_owned()),
    });
    app.on_matrix(MatrixEvent::BrowserLoginBack {
        homeserver: Some("example.org".to_owned()),
        again: false,
    });
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("the login screen is gone");
    };
    assert_eq!(form.homeserver.as_str(), "example.org");
    assert!(form.busy.is_none());
    assert!(form.error.is_some());

    app.on_matrix(MatrixEvent::BrowserLoginBack {
        homeserver: Some("other.example.org".to_owned()),
        again: true,
    });
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("the login screen is gone");
    };
    assert_eq!(form.homeserver.as_str(), "other.example.org");
    assert_eq!(form.busy.as_deref(), Some("Going to the login page…"));
    let _ = app.take_os_requests();
    let url = "https://account.example.org/authorize";
    app.on_matrix(MatrixEvent::BrowserLoginUrl(url.to_owned()));
    assert_eq!(
        app.take_os_requests(),
        [OsRequest::Navigate(url.to_owned())]
    );
    // Its Debug names no homeserver.
    let back = MatrixEvent::BrowserLoginBack {
        homeserver: Some("secret.example.org".to_owned()),
        again: true,
    };
    assert_eq!(
        format!("{back:?}"),
        "BrowserLoginBack(homeserver: true, again: true)"
    );

    // A login again keeps its own homeserver.
    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://matrix.example.org".to_owned(),
            user_id: "@me:example.org".to_owned(),
            device_id: "DEVICE".to_owned(),
            kind: ReauthKind::Browser,
            client_id: Some("C".to_owned()),
        },
        reason: "Log in again.".to_owned(),
    });
    app.on_matrix(MatrixEvent::BrowserLoginBack {
        homeserver: Some("example.org".to_owned()),
        again: true,
    });
    let Some(Modal::Login(form)) = &app.modal else {
        panic!("the login screen is gone");
    };
    assert_eq!(form.homeserver.as_str(), "https://matrix.example.org");
    assert!(form.busy.is_some());
}

/// The "Log out" of the re-authenticate form deletes the stores kept from earlier
/// logins of the account too (the worker counts them right after the form's event): its
/// offer says so, as the settings' logout does.
#[test]
fn the_reauth_form_s_logout_offer_names_the_earlier_stores() {
    use crate::matrix::{MatrixEvent, ReauthKind, ReauthTarget};
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.on_matrix(MatrixEvent::NeedReauth {
        target: ReauthTarget {
            homeserver: "https://matrix.example.org".to_owned(),
            user_id: "@me:example.org".to_owned(),
            device_id: "DEVICE".to_owned(),
            kind: ReauthKind::Password,
            client_id: None,
        },
        reason: "Log in again.".to_owned(),
    });
    app.on_matrix(MatrixEvent::Queued {
        request: None,
        queued: crate::matrix::Queued::Nothing,
        drafts: Vec::new(),
    });
    assert_eq!(app.logout_offer(), LoginForm::LOGOUT_OFFER);
    app.on_matrix(MatrixEvent::EarlierStores(2));
    key(&mut app, KeyCode::Esc);
    let (_, screen) = render(&mut app, 100, 30);
    assert!(screen.contains("Log out here?"), "{screen}");
    let offer = app.logout_offer();
    assert!(offer.starts_with(LoginForm::LOGOUT_OFFER), "{offer}");
    assert!(
        offer.ends_with("also deletes the 2 stores kept here from earlier logins of this account, with their keys."),
        "{offer}"
    );
}

/// The re-authenticate form is no dead end: "Log out" logs out of the session waiting
/// for a login again, in the browser and in the terminal. Esc shows what it loses, and
/// never moves the focus: logging out is an act of its own (Tab to it and Enter, or a
/// tap), never Esc then Enter. The login screen itself has no such button.
#[test]
fn the_reauth_form_offers_to_log_out() {
    use crate::matrix::{MatrixCmd, MatrixEvent, ReauthKind, ReauthTarget};
    for platform in [Platform::Browser, Platform::Terminal] {
        for kind in [ReauthKind::Password, ReauthKind::Browser] {
            let mut app = App::demo();
            app.set_platform(platform);
            let (handle, mut commands) = MatrixHandle::for_test();
            app.matrix = Some(handle);
            let ask = |app: &mut App| {
                app.on_matrix(MatrixEvent::NeedReauth {
                    target: ReauthTarget {
                        homeserver: "https://matrix.example.org".to_owned(),
                        user_id: "@me:example.org".to_owned(),
                        device_id: "DEVICE".to_owned(),
                        kind,
                        client_id: None,
                    },
                    reason: "Log in again.".to_owned(),
                });
                app.after_a_pause();
            };
            ask(&mut app);
            let (_, screen) = render(&mut app, 100, 30);
            assert!(screen.contains("Log out"), "{screen}");
            assert!(screen.contains("Esc log out"), "{screen}");
            assert!(!screen.contains("Log out here?"), "{screen}");
            let form = |app: &App| match &app.modal {
                Some(Modal::Login(form)) => form.clone(),
                _ => panic!("the form is gone"),
            };
            let asks = |app: &App| app.question() == Some(&About::LogoutAtLogin);
            let start = form(&app).focus;
            assert_ne!(start, LoginForm::LOGOUT_BUTTON);

            // Esc shows the offer, what it loses, and leaves the focus; Esc again takes
            // it back.
            key(&mut app, KeyCode::Esc);
            assert_eq!(form(&app).focus, start);
            assert!(asks(&app));
            let (_, screen) = render(&mut app, 100, 30);
            assert!(screen.contains("Log out here?"), "{screen}");
            assert!(screen.contains("backed up"), "{screen}");
            assert!(screen.contains("Esc back"), "{screen}");
            assert!(screen.contains("Enter continue"), "{screen}");
            key(&mut app, KeyCode::Esc);
            assert!(!asks(&app));
            assert_eq!(form(&app).focus, start);
            assert!(commands.try_recv().is_err());

            // Esc then Enter never logs out: Enter is the form's own login.
            key(&mut app, KeyCode::Esc);
            key(&mut app, KeyCode::Enter);
            let sent: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
            assert!(
                !sent
                    .iter()
                    .any(|command| matches!(command, MatrixCmd::Logout)),
                "{platform:?}"
            );
            let Some(Modal::Login(_)) = &app.modal else {
                panic!("the form is gone");
            };

            // Tab to the button shows the offer; Enter on it logs out.
            ask(&mut app);
            while form(&app).focus != LoginForm::LOGOUT_BUTTON {
                key(&mut app, KeyCode::Tab);
                assert!(commands.try_recv().is_err());
            }
            assert!(asks(&app));
            let (_, screen) = render(&mut app, 100, 30);
            assert!(screen.contains("Log out here?"), "{screen}");
            assert!(screen.contains("Enter log out"), "{screen}");
            // Off the button the offer goes, and back on it, it shows again.
            key(&mut app, KeyCode::Tab);
            assert!(!asks(&app));
            key(&mut app, KeyCode::BackTab);
            assert!(asks(&app));
            app.is_seen();
            key(&mut app, KeyCode::Enter);
            assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Logout)));
            assert_eq!(form(&app).busy.as_deref(), Some("Logging out…"));

            // The button by mouse (its action): the offer first, then the logout.
            ask(&mut app);
            app.perform(Action::LoginLogout);
            assert!(commands.try_recv().is_err());
            assert!(asks(&app));
            app.is_seen();
            app.perform(Action::LoginLogout);
            assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Logout)));
            // After Esc showed the offer, a tap on the button is the confirmation.
            ask(&mut app);
            key(&mut app, KeyCode::Esc);
            app.is_seen();
            app.perform(Action::LoginLogout);
            assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Logout)));
            // The worker then says so, and asks for a login.
            app.on_matrix(MatrixEvent::LoggedOut);
            let reload = app.take_os_requests().contains(&OsRequest::Reload);
            assert_eq!(reload, platform.is_browser(), "{platform:?}");
        }

        // The login screen has no "Log out", and Esc there does nothing.
        let mut app = App::demo();
        app.set_platform(platform);
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        let (_, screen) = render(&mut app, 100, 30);
        assert!(!screen.contains("Log out"), "{screen}");
        assert!(!screen.contains("Esc"), "{screen}");
        key(&mut app, KeyCode::Esc);
        app.perform(Action::LoginLogout);
        app.perform(Action::LoginLogout);
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("the login screen is gone");
        };
        assert!(form.busy.is_none());
        assert_eq!(app.question(), None);
        assert!(commands.try_recv().is_err());
        for _ in 0..8 {
            key(&mut app, KeyCode::Tab);
            let Some(Modal::Login(form)) = &app.modal else {
                panic!("the login screen is gone");
            };
            assert_ne!(form.focus, LoginForm::LOGOUT_BUTTON);
        }
    }
}

/// On a page on plain http elsewhere than this machine there is no login by the
/// browser: the login screen has no such button, says why, and Tab skips it. A login
/// again by the browser keeps its only button.
#[test]
fn a_page_without_browser_login_says_why() {
    let login = |offered: bool, reauth: Option<crate::matrix::ReauthKind>| {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_browser_login_offered(offered);
        app.matrix = Some(MatrixHandle::for_test().0);
        app.on_matrix(match reauth {
            None => crate::matrix::MatrixEvent::NeedLogin { reason: None },
            Some(kind) => crate::matrix::MatrixEvent::NeedReauth {
                target: crate::matrix::ReauthTarget {
                    homeserver: "https://matrix.example.org".to_owned(),
                    user_id: "@me:example.org".to_owned(),
                    device_id: "DEVICE".to_owned(),
                    kind,
                    client_id: None,
                },
                reason: "Log in again.".to_owned(),
            },
        });
        let (_, screen) = render(&mut app, 100, 30);
        (app, screen)
    };

    let (_, offered) = login(true, None);
    assert!(offered.contains("Log in with browser"), "{offered}");
    assert!(!offered.contains("needs this page on https"), "{offered}");

    let (mut app, plain) = login(false, None);
    assert!(!plain.contains("Log in with browser"), "{plain}");
    assert!(plain.contains("needs this page on https"), "{plain}");
    for _ in 0..6 {
        key(&mut app, KeyCode::Tab);
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("the login screen is gone");
        };
        assert_ne!(form.focus, LoginForm::BROWSER_BUTTON);
        assert!(!form.allows_browser());
    }

    let (_, again) = login(false, Some(crate::matrix::ReauthKind::Browser));
    assert!(again.contains("Log in with browser"), "{again}");

    // Said together with what else the login screen says (agy L3).
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_login_offered(false);
    app.matrix = Some(MatrixHandle::for_test().0);
    app.on_matrix(crate::matrix::MatrixEvent::NeedLogin {
        reason: Some("Your session has expired. Please log in again.".to_owned()),
    });
    let (_, both) = render(&mut app, 100, 30);
    assert!(both.contains("Your session has expired"), "{both}");
    assert!(both.contains("needs this page on https"), "{both}");
    // A login again by password never shows a browser login: nothing to say why.
    let (_, again) = login(false, Some(crate::matrix::ReauthKind::Password));
    assert!(again.contains("Log in again."), "{again}");
    assert!(!again.contains("needs this page on https"), "{again}");

    // The longest note there, after "Log out" on the re-authenticate form, fits with it
    // to its last word (agy's re-review, N1).
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.set_browser_login_offered(false);
    app.matrix = Some(MatrixHandle::for_test().0);
    app.on_matrix(crate::matrix::MatrixEvent::NeedLogin {
        reason: Some(crate::matrix::LOGGED_OUT_EXPIRED.to_owned()),
    });
    let (_, both) = render(&mut app, 100, 30);
    assert!(both.contains("Logged out here."), "{both}");
    assert!(both.contains("on your account."), "{both}");
    assert!(both.contains("with a password here."), "{both}");
}

fn toast(app: &App) -> Option<&str> {
    app.toast.as_ref().map(|(text, _)| text.as_str())
}

#[test]
fn a_refused_link_and_a_failed_copy_are_said() {
    let mut app = rich_app(Platform::Browser);
    let _ = app.take_dirty();
    app.on_open_refused();
    assert_eq!(toast(&app), Some("This link cannot be opened here"));
    assert!(
        app.take_dirty(),
        "the shell's answer comes outside any event"
    );
    app.on_copy_failed();
    assert_eq!(toast(&app), Some("Could not copy"));
    assert!(app.take_dirty());

    // A copy that came to nothing does not stay said in the popup that asked.
    app.open_user_info("@bob:example.org".into(), None, None);
    let Some(Modal::UserInfo(popup)) = &mut app.modal else {
        panic!("the user's popup did not open");
    };
    popup.notice = Some("Copied Matrix ID".to_owned());
    app.on_copy_failed();
    let Some(Modal::UserInfo(popup)) = &app.modal else {
        panic!("the user's popup closed");
    };
    assert_eq!(popup.notice, None);
    assert_eq!(toast(&app), Some("Could not copy"));
}

const PERMISSIONS: [NotificationPermission; 4] = [
    NotificationPermission::Default,
    NotificationPermission::Granted,
    NotificationPermission::Denied,
    NotificationPermission::Unavailable,
];

fn browser_app(mode: NotifyMode, permission: NotificationPermission) -> App {
    let mut app = App::demo();
    app.set_platform(Platform::Browser);
    app.notify_mode = mode;
    app.notification_permission = permission;
    app
}

/// Opens the settings with the notifications row selected.
fn settings_at_notifications(app: &mut App) {
    app.perform(Action::OpenSettings);
    for _ in 0..Setting::ALL.len() {
        if matches!(&app.modal, Some(Modal::Settings(menu)) if menu.current() == Setting::Notifications)
        {
            return;
        }
        key(app, KeyCode::Down);
    }
    panic!("the notifications row was not reached");
}

fn notifications_index() -> usize {
    Setting::ALL
        .iter()
        .position(|&setting| setting == Setting::Notifications)
        .unwrap()
}

#[test]
fn the_notifications_row_says_what_the_browser_answered() {
    use NotificationPermission::{Default, Denied, Granted, Unavailable};
    let cases = [
        (NotifyMode::Auto, Default, "browser"),
        (NotifyMode::Auto, Granted, "allowed"),
        (NotifyMode::Auto, Denied, "blocked"),
        (NotifyMode::Auto, Unavailable, "not available"),
        (NotifyMode::Off, Default, "off"),
        (NotifyMode::Off, Granted, "off"),
        (NotifyMode::Off, Denied, "off (blocked)"),
        (NotifyMode::Off, Unavailable, "not available"),
    ];
    for (mode, permission, said) in cases {
        let mut app = browser_app(mode, permission);
        assert_eq!(
            app.setting_value(Setting::Notifications),
            said,
            "{mode:?} {permission:?}"
        );
        // The command palette says the same.
        let palette = Palette::open(app.palette_context());
        let entry = palette
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::Setting(Setting::Notifications)))
            .expect("the notifications setting in the palette");
        assert_eq!(entry.hint.as_deref(), Some(said), "{mode:?} {permission:?}");
        // The terminal knows nothing of it.
        app.set_platform(Platform::Terminal);
        assert_eq!(
            app.setting_value(Setting::Notifications),
            if mode == NotifyMode::Off { "off" } else { "on" }
        );
    }
}

#[test]
fn allow_is_offered_only_until_the_browser_has_answered() {
    for permission in PERMISSIONS {
        for width in [90u16, 45] {
            let mut app = browser_app(NotifyMode::Auto, permission);
            settings_at_notifications(&mut app);
            let (_, screen) = render(&mut app, width, 45);
            let allow = app
                .hits
                .rect_of(HitId::Setting(notifications_index(), 1))
                .is_some();
            let asking = permission == NotificationPermission::Default;
            assert_eq!(
                allow, asking,
                "{permission:?} at {width} columns:\n{screen}"
            );
            assert_eq!(
                screen.contains("Allow notifications"),
                asking && width == 90,
                "{permission:?} at {width} columns:\n{screen}"
            );
            if width == 90 {
                // The state, and a word of the hint under the rows.
                let (state, hint) = match permission {
                    NotificationPermission::Default => ("browser", "Needs this page open"),
                    NotificationPermission::Granted => ("allowed", "Allowed"),
                    NotificationPermission::Denied => ("blocked", "browser's"),
                    NotificationPermission::Unavailable => ("not available", "iPhone,"),
                };
                assert!(screen.contains(state), "{permission:?}:\n{screen}");
                assert!(screen.contains(hint), "{permission:?}:\n{screen}");
            }
        }
    }
    // The terminal's row is as it was.
    let mut term = App::demo();
    settings_at_notifications(&mut term);
    let (_, screen) = render(&mut term, 90, 45);
    assert!(!screen.contains("Allow notifications"), "{screen}");
    assert!(
        term.hits
            .rect_of(HitId::Setting(notifications_index(), 1))
            .is_none()
    );
}

#[test]
fn the_permission_is_asked_for_only_where_asking_can_change_it() {
    let asks = |mode, permission, delta| {
        let mut app = browser_app(mode, permission);
        app.change_setting(Setting::Notifications, delta);
        (
            app.take_os_requests() == vec![OsRequest::RequestNotificationPermission],
            app.notify_mode,
            toast(&app).map(str::to_owned),
        )
    };
    use NotificationPermission::{Default, Denied, Granted, Unavailable};
    // Not asked yet, or asked and blocked (it may have been unblocked since): ask.
    assert!(asks(NotifyMode::Off, Default, 1).0);
    assert!(asks(NotifyMode::Auto, Default, 1).0);
    assert!(asks(NotifyMode::Auto, Denied, 1).0);
    assert!(asks(NotifyMode::Off, Denied, 0).0);
    // Allowed already: nothing to ask, and the switch only switches.
    assert_eq!(
        asks(NotifyMode::Auto, Granted, 1),
        (false, NotifyMode::Auto, None)
    );
    assert_eq!(asks(NotifyMode::Auto, Granted, 0).1, NotifyMode::Off);
    assert_eq!(
        asks(NotifyMode::Off, Granted, 0),
        (false, NotifyMode::Auto, None)
    );
    // No notifications here: said, and nothing changes.
    assert_eq!(
        asks(NotifyMode::Off, Unavailable, 1),
        (
            false,
            NotifyMode::Off,
            Some("Notifications are not available in this browser".to_owned())
        )
    );
    assert_eq!(asks(NotifyMode::Off, Unavailable, 0).1, NotifyMode::Off);
}

#[test]
fn the_browser_shows_notices_only_once_it_allowed_them() {
    let elsewhere = || Notice {
        room_id: "!elsewhere:example.org".into(),
        room: "Elsewhere".into(),
        sender: "alice".into(),
        body: "hi".into(),
        highlight: false,
        thread: None,
    };
    let reminder = || crate::notify::DueReminder {
        notice: elsewhere(),
        event: None,
        count: 2,
    };
    for permission in PERMISSIONS {
        let allowed = permission == NotificationPermission::Granted;
        let mut app = browser_app(NotifyMode::Auto, permission);
        app.on_notice(elsewhere());
        assert_eq!(
            app.pending_notices.len(),
            usize::from(allowed),
            "{permission:?}"
        );
        app.bookmarks.notices.push(reminder());
        let ready = app.take_notices_with_icons();
        assert_eq!(ready.items.len(), usize::from(allowed), "{permission:?}");
        assert_eq!(
            ready.reminders.len(),
            usize::from(allowed),
            "{permission:?}"
        );
        // What is not shown is not kept for later either.
        assert!(app.bookmarks.notices.is_empty() && app.pending_notices.is_empty());
    }

    // Blocked while notices wait: they go.
    let mut app = browser_app(NotifyMode::Auto, NotificationPermission::Granted);
    app.on_notice(elsewhere());
    app.bookmarks.notices.push(reminder());
    assert_eq!(app.pending_notices.len(), 1);
    app.on_notification_permission(NotificationPermission::Denied);
    assert!(app.pending_notices.is_empty() && app.bookmarks.notices.is_empty());

    // The same answer again changes nothing and asks for no frame.
    let _ = app.take_dirty();
    app.on_notification_permission(NotificationPermission::Denied);
    assert!(!app.take_dirty());
    app.on_notification_permission(NotificationPermission::Granted);
    assert!(app.take_dirty());

    // The terminal never asks the browser: its notices come whatever the field says.
    let mut term = App::demo();
    term.notify_mode = NotifyMode::Desktop;
    term.notification_permission = NotificationPermission::Denied;
    term.on_notice(elsewhere());
    assert_eq!(term.pending_notices.len(), 1);
    assert_eq!(term.take_notices_with_icons().items.len(), 1);
}

#[test]
fn notification_failure_reports_plain_toast() {
    use crate::notify::NotificationFailure;

    let mut app = browser_app(NotifyMode::Auto, NotificationPermission::Granted);
    let _ = app.take_dirty();
    app.on_notification_failed(NotificationFailure::WorkerFailed);
    assert!(app.take_dirty());
    assert_eq!(
        toast(&app),
        Some("Notifications could not start the app's worker")
    );
    app.on_notification_failed(NotificationFailure::WorkerNotReady);
    assert!(app.take_dirty());
    assert_eq!(
        toast(&app),
        Some("Notifications are not available yet; try again in a moment")
    );
    app.on_notification_failed(NotificationFailure::Unavailable);
    assert!(app.take_dirty());
    assert_eq!(
        toast(&app),
        Some("Notifications are not available in this browser")
    );
}

#[test]
fn open_room_at_main_bottom_requires_unscrolled_main_timeline() {
    let mut app = browser_app(NotifyMode::Auto, NotificationPermission::Granted);
    let room_id = app.open_room_id().expect("open room").to_owned();
    assert_eq!(app.open_room_at_main_bottom(), Some(room_id.as_str()));

    app.timeline.scroll = 3;
    assert_eq!(app.open_room_at_main_bottom(), None);
    app.timeline.scroll = 0;

    app.timeline.detached = true;
    assert_eq!(app.open_room_at_main_bottom(), None);
    app.timeline.detached = false;

    app.help_open = true;
    assert_eq!(app.open_room_at_main_bottom(), None);
    app.help_open = false;

    app.chat_closed = true;
    assert_eq!(app.open_room_at_main_bottom(), None);
    app.chat_closed = false;

    // Opening a thread view hides main-timeline bottom clearing.
    app.perform(Action::SelectOlder);
    app.perform(Action::OpenThread);
    assert!(app.thread_open());
    assert_eq!(app.open_room_at_main_bottom(), None);
    app.perform(Action::Back);
    assert!(!app.thread_open());
    assert_eq!(app.open_room_at_main_bottom(), Some(room_id.as_str()));
}

#[test]
fn browser_binds_matches_available_actions_and_active_context() {
    let ctrl = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    let alt = |c: char| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
    let plain = |code: KeyCode| KeyEvent::new(code, KeyModifiers::NONE);

    let mut term = rich_app(Platform::Terminal);
    let mut web = rich_app(Platform::Browser);
    let _ = render(&mut term, 100, 30);
    let _ = render(&mut web, 100, 30);

    // Default visible chords are bound on both platforms.
    for ev in [
        ctrl('p'),
        ctrl('f'),
        ctrl('k'),
        KeyEvent::new(KeyCode::Left, KeyModifiers::ALT),
        KeyEvent::new(KeyCode::Right, KeyModifiers::ALT),
        KeyEvent::new(KeyCode::Up, KeyModifiers::ALT),
        KeyEvent::new(KeyCode::Down, KeyModifiers::ALT),
        plain(KeyCode::F(1)),
        plain(KeyCode::F(2)),
        plain(KeyCode::F(4)),
        alt('e'),
        KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
        plain(KeyCode::Char('a')),
        plain(KeyCode::Enter),
        plain(KeyCode::Tab),
        plain(KeyCode::Esc),
        plain(KeyCode::Up),
    ] {
        assert!(term.binds(ev), "expected Terminal to bind {ev:?}");
        assert!(web.binds(ev), "expected Browser to bind {ev:?}");
    }

    // Actions hidden on Browser (SearchEverywhere, Quit, Suspend, RecordVoice)
    // are bound on Terminal and left to the browser on Browser.
    for ev in [ctrl('g'), ctrl('q'), ctrl('z'), alt('m')] {
        assert!(term.binds(ev), "expected Terminal to bind {ev:?}");
        assert!(!web.binds(ev), "expected Browser not to bind {ev:?}");
    }

    // Unbound browser chords stay the browser's on both platforms.
    for ev in [
        ctrl('r'),
        ctrl('l'),
        ctrl('v'),
        ctrl('t'),
        KeyEvent::new(KeyCode::Tab, KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('='), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('-'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('0'), KeyModifiers::CONTROL),
        plain(KeyCode::F(5)),
        plain(KeyCode::F(11)),
        plain(KeyCode::F(12)),
        plain(KeyCode::Insert),
        KeyEvent::new(KeyCode::Insert, KeyModifiers::SHIFT),
        plain(KeyCode::PrintScreen),
        plain(KeyCode::Pause),
    ] {
        assert!(!term.binds(ev), "expected Terminal not to bind {ev:?}");
        assert!(!web.binds(ev), "expected Browser not to bind {ev:?}");
    }

    // Ctrl-C: empty draft shows the quit hint on Terminal (true), does nothing on
    // Browser (false); non-empty draft clears the draft on both (true).
    assert!(term.binds(ctrl('c')));
    assert!(!web.binds(ctrl('c')));
    web.composer.insert("hello");
    assert!(web.binds(ctrl('c')));
    web.composer.take();

    // Context sensitivity: line-editing chords apply in Composer/Sidebar, not Timeline.
    web.set_focus(Pane::Composer);
    assert!(web.binds(ctrl('a')));
    assert!(web.binds(ctrl('e')));
    assert!(web.binds(ctrl('w')));
    assert!(web.binds(alt('b')));
    assert!(web.binds(alt('f')));
    assert!(!web.binds(ctrl('u')));

    web.set_focus(Pane::Sidebar);
    assert!(web.binds(ctrl('u')));
    assert!(web.binds(ctrl('a')));

    web.set_focus(Pane::Timeline);
    assert!(!web.binds(ctrl('a')));
    assert!(!web.binds(ctrl('e')));
    assert!(!web.binds(ctrl('w')));
    assert!(!web.binds(ctrl('u')));

    // Modals: only their own chords, line-edit chords (when focused on text), and plain keys.
    web.perform(Action::OpenPalette);
    assert!(web.binds(ctrl('p')));
    assert!(web.binds(ctrl('n')));
    assert!(web.binds(alt('p')));
    assert!(web.binds(ctrl('u')));
    assert!(!web.binds(ctrl('f')));
    assert!(!web.binds(ctrl('g')));
    assert!(!web.binds(ctrl('r')));
    assert!(!web.binds(plain(KeyCode::F(5))));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));

    web.perform(Action::OpenSettings);
    assert!(web.binds(plain(KeyCode::F(2))));
    // Up in its list.
    assert!(web.binds(ctrl('p')));
    assert!(!web.binds(ctrl('g')));
    assert!(!web.binds(plain(KeyCode::F(5))));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));

    web.perform(Action::Search);
    assert!(matches!(web.modal, Some(Modal::Search(_))));
    assert!(web.binds(ctrl('f')));
    assert!(web.binds(ctrl('u')));
    // The palette and the settings take its place (not the browser's print dialog).
    assert!(web.binds(ctrl('p')));
    assert!(web.binds(plain(KeyCode::F(2))));
    assert!(!web.binds(ctrl('r')));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));

    // Keybinds capture mode accepts every key so the user can rebind to it.
    web.perform(Action::Setting(Setting::Keys));
    web.on_event(InputEvent::Key(plain(KeyCode::Enter)));
    assert!(web.is_keybinds_capturing());
    assert!(web.binds(plain(KeyCode::F(5))));
    assert!(web.binds(ctrl('r')));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));

    // Custom rebinds follow the same availability filter, including when a hidden action
    // shadows a composer line-editing chord (on_key matches the keymap before edit_composer).
    web.set_focus(Pane::Composer);
    web.keymap.apply_rebind(
        Context::Global,
        Action::OpenPalette,
        KeyCode::F(5),
        KeyModifiers::NONE,
    );
    assert!(web.binds(plain(KeyCode::F(5))));
    web.keymap.apply_rebind(
        Context::Global,
        Action::Quit,
        KeyCode::F(6),
        KeyModifiers::NONE,
    );
    assert!(!web.binds(plain(KeyCode::F(6))));
    web.keymap.apply_rebind(
        Context::Global,
        Action::Quit,
        KeyCode::Char('w'),
        KeyModifiers::CONTROL,
    );
    assert!(!web.binds(ctrl('w')));
    term.keymap.apply_rebind(
        Context::Global,
        Action::Quit,
        KeyCode::F(6),
        KeyModifiers::NONE,
    );
    assert!(term.binds(plain(KeyCode::F(6))));

    // Modal-specific chords: context menu toggle, keywords Ctrl-P/N.
    web.open_menu_by_key();
    assert!(matches!(web.modal, Some(Modal::Menu(_))));
    assert!(web.binds(plain(KeyCode::Menu)));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));

    web.perform(Action::Setting(Setting::Keywords));
    assert!(matches!(web.modal, Some(Modal::Keywords(_))));
    assert!(web.binds(ctrl('p')));
    assert!(web.binds(ctrl('n')));
    assert!(!web.binds(ctrl('r')));
    web.on_event(InputEvent::Key(plain(KeyCode::Esc)));
}

/// The rows only the browser offers (`Apps::OnlyBrowser`, "Enter on phones"): in the
/// browser's settings and palette and working there; in the terminal not in the menu,
/// not in the palette, and a value in a native configuration file is read and ignored.
#[test]
fn browser_only_settings_are_the_browsers_and_absent_in_the_terminal() {
    let mut term_app = App::demo();
    term_app.perform(Action::OpenSettings);
    let Some(Modal::Settings(term_menu)) = term_app.modal.clone() else {
        panic!("Terminal settings did not open");
    };
    let mut web_app = App::demo();
    web_app.set_platform(Platform::Browser);
    web_app.perform(Action::OpenSettings);
    let Some(Modal::Settings(web_menu)) = web_app.modal.clone() else {
        panic!("Browser settings did not open");
    };
    let term_palette = Palette::open(term_app.palette_context());
    let web_palette = Palette::open(web_app.palette_context());
    let (_, term_screen) = render(&mut term_app, 90, 50);
    let (_, web_screen) = render(&mut web_app, 90, 50);
    for setting in of_only(Apps::OnlyBrowser) {
        let target = Target::Action(Action::Setting(setting));
        assert!(web_menu.shows(setting), "{setting:?} missing in Browser");
        assert!(
            !term_menu.shows(setting),
            "{setting:?} leaked into Terminal"
        );
        assert!(web_palette.entries.iter().any(|e| e.target == target));
        assert!(!term_palette.entries.iter().any(|e| e.target == target));
        assert!(web_screen.contains(setting.label()), "{web_screen}");
        assert!(!term_screen.contains(setting.label()), "{term_screen}");
        // Not a key either: nothing in the key list or the help names it.
        assert!(
            !ACTIONS
                .iter()
                .any(|spec| spec.action == Action::Setting(setting))
        );
    }
    assert!(web_screen.contains("Enter on phones"), "{web_screen}");
    assert!(web_screen.contains("new line"), "{web_screen}");

    // In the browser the row cycles and is kept (a configuration file there is stored).
    let storage = MemStorage::default();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(storage.clone()),
        Box::new(NothingHere),
        None,
        ColorScheme::Dark,
    );
    app.set_platform(Platform::Browser);
    app.config_stored = true;
    assert!(!app.phone_enter_sends());
    assert_eq!(app.setting_value(Setting::PhoneEnter), "new line");
    app.perform(Action::Setting(Setting::PhoneEnter));
    assert!(app.phone_enter_sends());
    assert_eq!(app.setting_value(Setting::PhoneEnter), "send");
    assert_eq!(
        app.toast.as_ref().map(|(t, _)| t.as_str()),
        Some("Enter on phones: send")
    );
    assert_eq!(
        Config::load_from(&storage).unwrap().phone_enter,
        PhoneEnter::Send
    );
    app.perform(Action::Setting(Setting::PhoneEnter));
    assert!(!app.phone_enter_sends());
    assert_eq!(
        Config::load_from(&storage).unwrap().phone_enter,
        PhoneEnter::Newline
    );

    // A native configuration file with the value: read, nothing ignored, never obeyed.
    let config = Config::parse("phone_enter = \"send\"").expect("valid config");
    assert!(config.ignored.is_empty(), "{:?}", config.ignored);
    assert_eq!(config.phone_enter, PhoneEnter::Send);
    assert!(format!("{config:?}").contains("Send"));
    let storage = MemStorage::default();
    let mut term = App::new_in_scheme(
        &config,
        Box::new(storage.clone()),
        Box::new(NothingHere),
        None,
        ColorScheme::Dark,
    );
    term.config_stored = true;
    term.dirty = false;
    term.perform(Action::Setting(Setting::PhoneEnter));
    term.change_setting(Setting::PhoneEnter, 0);
    assert!(!term.dirty, "the terminal ignores the row");
    assert!(term.toast.is_none());
    assert!(!storage.exists(&Key::Config), "nothing written");
    // What the debug output says is the enum, nothing private.
    let shown = format!("{term:?}");
    assert!(shown.contains("phone_enter: Send"), "{shown}");

    // Browser-only TextSize: 15 px default, steps 10..=24, persists, ignored in Terminal.
    let storage = MemStorage::default();
    let mut app = App::new_in_scheme(
        &Config::default(),
        Box::new(storage.clone()),
        Box::new(NothingHere),
        None,
        ColorScheme::Dark,
    );
    app.set_platform(Platform::Browser);
    app.config_stored = true;
    assert_eq!(app.text_size(), crate::config::TEXT_SIZE_DEFAULT);
    assert_eq!(app.setting_value(Setting::TextSize), "15 px");
    assert!(app.step_text_size(2));
    assert_eq!(app.text_size(), 17);
    assert_eq!(app.setting_value(Setting::TextSize), "17 px");
    assert_eq!(Config::load_from(&storage).unwrap().text_size, 17);
    // Clamps at bounds without spurious writes.
    assert!(app.step_text_size(20));
    assert_eq!(app.text_size(), crate::config::TEXT_SIZE_MAX);
    assert!(!app.step_text_size(1));
    assert!(app.step_text_size(-30));
    assert_eq!(app.text_size(), crate::config::TEXT_SIZE_MIN);
    assert!(!app.step_text_size(-1));
    // Settings Left/Right step -1/+1, Enter (delta 0) leaves unchanged.
    app.change_setting(Setting::TextSize, 1);
    assert_eq!(app.text_size(), 11);
    app.change_setting(Setting::TextSize, 0);
    assert_eq!(app.text_size(), 11);
    app.change_setting(Setting::TextSize, -1);
    assert_eq!(app.text_size(), 10);
    // Terminal ignores Setting::TextSize and step_text_size.
    let term_storage = MemStorage::default();
    let mut term = App::new_in_scheme(
        &Config::parse("text_size = 20").unwrap(),
        Box::new(term_storage.clone()),
        Box::new(NothingHere),
        None,
        ColorScheme::Dark,
    );
    term.config_stored = true;
    term.dirty = false;
    term.perform(Action::Setting(Setting::TextSize));
    term.change_setting(Setting::TextSize, 1);
    assert!(!term.step_text_size(1));
    assert!(!term.dirty, "terminal ignores text_size");
    assert_eq!(term.text_size(), 20);
    assert!(!term_storage.exists(&Key::Config), "nothing written");

    // Browser-only Connection: read-only, shows every sync state, Terminal ignores it.
    for (sync, expected) in [
        (None, "demo data"),
        (Some(crate::matrix::SyncStatus::Synced), "synced"),
        (Some(crate::matrix::SyncStatus::Connecting), "connecting…"),
        (Some(crate::matrix::SyncStatus::NoAnswer), "no answer"),
        (Some(crate::matrix::SyncStatus::Offline), "offline"),
        (Some(crate::matrix::SyncStatus::Stopped), "stopped"),
        (
            Some(crate::matrix::SyncStatus::Error("boom".into())),
            "sync error",
        ),
    ] {
        app.sync = sync;
        assert_eq!(app.setting_value(Setting::Connection), expected);
    }
    app.dirty = false;
    app.change_setting(Setting::Connection, 1);
    app.change_setting(Setting::Connection, -1);
    app.change_setting(Setting::Connection, 0);
    assert!(!app.dirty, "Connection is read-only");
    term.perform(Action::Setting(Setting::Connection));
    term.change_setting(Setting::Connection, 0);
    assert!(!term.dirty, "terminal ignores Connection");
}

#[test]
fn the_browsers_key_bindings_editor_names_no_mpv() {
    // The terminal's words name the player that pauses and seeks.
    let mut term = rich_app(Platform::Terminal);
    term.perform(Action::Setting(Setting::Keys));
    let Some(Modal::Keybinds(term_editor)) = &term.modal else {
        panic!("Terminal keybinds editor did not open");
    };
    assert!(
        term_editor
            .rows()
            .iter()
            .any(|row| row.description == "Pause or resume audio (mpv)"),
        "{:?}",
        term_editor.rows()
    );

    // The page plays itself: no row of the browser's list names mpv.
    let mut web = rich_app(Platform::Browser);
    web.perform(Action::Setting(Setting::Keys));
    let Some(Modal::Keybinds(editor)) = web.modal.as_mut() else {
        panic!("Browser keybinds editor did not open");
    };
    for row in editor.rows() {
        assert!(!row.description.contains("mpv"), "{row:?}");
    }
    let pause = editor
        .rows()
        .iter()
        .position(|row| row.action == Action::PauseAudio)
        .expect("pause is offered in the browser");
    assert_eq!(editor.rows()[pause].description, "Pause or resume audio");
    let back = editor
        .rows()
        .iter()
        .position(|row| row.action == Action::SeekAudio(Dir::Left))
        .expect("seeking is offered in the browser");
    editor.selected = pause;
    let (_, shown) = render(&mut web, 100, 40);
    assert!(!shown.contains("mpv"), "{shown}");

    // Asking for a key, and the word once it is bound.
    key(&mut web, KeyCode::Enter);
    let (_, shown) = render(&mut web, 100, 40);
    assert!(shown.contains("Press a key for"), "{shown}");
    assert!(!shown.contains("mpv"), "{shown}");
    key(&mut web, KeyCode::F(12));
    let Some(Modal::Keybinds(editor)) = web.modal.as_mut() else {
        panic!("the editor closed");
    };
    let (said, error) = editor.feedback.clone().expect("a word on the binding");
    assert!(!error, "{said}");
    assert!(said.ends_with(" to Pause or resume audio"), "{said}");

    // The key taken by another action: that one is named in the browser's words too.
    editor.selected = back;
    key(&mut web, KeyCode::Enter);
    key(&mut web, KeyCode::F(12));
    let Some(Modal::Keybinds(editor)) = &web.modal else {
        panic!("the editor closed");
    };
    assert!(
        matches!(
            editor.stage,
            crate::keymap::EditorStage::Conflict {
                displaced: Action::PauseAudio,
                ..
            }
        ),
        "{:?}",
        editor.stage
    );
    let (_, shown) = render(&mut web, 100, 40);
    assert!(
        shown.contains("is used by Pause or resume audio"),
        "{shown}"
    );
    assert!(!shown.contains("mpv"), "{shown}");
}

/// A start that could not open the saved session (a locked keyring, say) is not its
/// end: the login screen offers "Try again" first, with the focus on it, and says that
/// a login makes a new device. Enter, or a tap on it, has the worker restore again.
#[test]
fn a_blocked_start_offers_try_again_first_and_says_a_login_makes_a_new_device() {
    use crate::matrix::{Hold, MatrixCmd, MatrixEvent};
    for platform in [Platform::Terminal, Platform::Browser] {
        let mut app = App::demo();
        app.set_platform(platform);
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.on_matrix(MatrixEvent::Blocked {
            hold: Hold::Keyring,
            reason: "System keyring is locked: no unlock. Unlock it, then try again.".into(),
        });
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        assert_eq!(form.focus, LoginForm::TRY_AGAIN_BUTTON);
        let (_, screen) = render(&mut app, 80, 24);
        assert!(screen.contains("Try again"), "{screen}");
        assert!(screen.contains("Unlock it"), "{screen}");
        assert!(screen.contains("new device"), "{screen}");
        // A login is still there, after it.
        assert!(screen.contains("Username"), "{screen}");
        assert!(app.hits.rect_of(HitId::Do(Action::LoginRetry)).is_some());
        key(&mut app, KeyCode::Enter);
        assert!(matches!(commands.try_recv(), Ok(MatrixCmd::RetryRestore)));
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        assert_eq!(form.busy.as_deref(), Some("Trying again…"));
        // Once more is nothing while it runs.
        app.perform(Action::LoginRetry);
        assert!(commands.try_recv().is_err());
        // Nor does Esc stop it, nor say it would: what comes of it replaces the form.
        let (_, screen) = render(&mut app, 80, 24);
        assert!(!screen.contains("Esc cancel"), "{screen}");
        key(&mut app, KeyCode::Esc);
        assert!(commands.try_recv().is_err());
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        assert!(form.retrying());
        // Tab reaches the login after it, and back.
        app.on_matrix(MatrixEvent::Blocked {
            hold: Hold::Unreadable,
            reason: "Could not open local encrypted store.".into(),
        });
        app.after_a_pause();
        key(&mut app, KeyCode::Tab);
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        assert_eq!(form.focus, 0);
    }
    // A login screen that is not after a blocked start has no "Try again".
    let mut app = App::demo();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    let (_, screen) = render(&mut app, 80, 24);
    assert!(!screen.contains("Try again"), "{screen}");
    app.perform(Action::LoginRetry);
    assert!(commands.try_recv().is_err());
}

/// The login screen after a blocked start on a narrow phone: the button that does not
/// fit after "Try again" and "Log in" goes under them, whole; on a short screen the
/// login by the browser is shown while it has the focus, never focused unseen.
#[test]
fn a_blocked_start_shows_every_button_whole_and_each_one_focused() {
    use crate::matrix::{Hold, MatrixEvent};
    let mut app = App::demo();
    let (handle, _commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.on_matrix(MatrixEvent::Blocked {
        hold: Hold::Unreadable,
        reason: "Could not open local encrypted store.".into(),
    });
    let (_, screen) = render(&mut app, 40, 30);
    let retry = app.hits.rect_of(HitId::Do(Action::LoginRetry)).unwrap();
    let login = app.hits.rect_of(HitId::Do(Action::LoginSubmit)).unwrap();
    let browser = app.hits.rect_of(HitId::Do(Action::LoginBrowser)).unwrap();
    assert_eq!(login.y, retry.y, "{screen}");
    assert!(browser.y > retry.y, "{screen}");
    assert_eq!(usize::from(browser.width), " Log in with browser ".len());
    assert!(screen.contains("Log in with browser"), "{screen}");
    // Short: Tab through every button; the focused one is always drawn.
    let mut focused = std::collections::BTreeSet::new();
    for _ in 0..9 {
        key(&mut app, KeyCode::Tab);
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        let focus = form.focus;
        render(&mut app, 60, 10);
        let shown = match focus {
            LoginForm::TRY_AGAIN_BUTTON => app.hits.rect_of(HitId::Do(Action::LoginRetry)),
            LoginForm::PASSWORD_BUTTON => app.hits.rect_of(HitId::Do(Action::LoginSubmit)),
            LoginForm::BROWSER_BUTTON => app.hits.rect_of(HitId::Do(Action::LoginBrowser)),
            LoginForm::CODE_BUTTON => app.hits.rect_of(HitId::Do(Action::LoginQr)),
            field => app.hits.rect_of(HitId::Field(field)),
        };
        assert!(shown.is_some(), "the focus {focus} is not shown");
        focused.insert(focus);
    }
    for button in [LoginForm::BROWSER_BUTTON, LoginForm::CODE_BUTTON] {
        assert!(focused.contains(&button), "{button} is never focused");
    }
}

/// A profile a newer matrix-rat wrote: no login is offered (it would set that session
/// aside), only "Try again", and what to start instead.
#[test]
fn a_profile_of_a_newer_matrix_rat_offers_no_login() {
    use crate::matrix::{Hold, MatrixCmd, MatrixEvent};
    let mut app = App::demo();
    let (handle, mut commands) = MatrixHandle::for_test();
    app.matrix = Some(handle);
    app.on_matrix(MatrixEvent::Blocked {
        hold: Hold::Newer,
        reason: "This profile was last used by matrix-rat 9.0.0.".into(),
    });
    let (_, screen) = render(&mut app, 80, 24);
    assert!(screen.contains("Try again"), "{screen}");
    assert!(screen.contains("at least as new"), "{screen}");
    assert!(!screen.contains("Username"), "{screen}");
    assert!(!screen.contains("Log in with browser"), "{screen}");
    assert!(app.hits.rect_of(HitId::Do(Action::LoginSubmit)).is_none());
    for step in [KeyCode::Tab, KeyCode::BackTab] {
        key(&mut app, step);
        let Some(Modal::Login(form)) = &app.modal else {
            panic!("no login screen");
        };
        assert_eq!(form.focus, LoginForm::TRY_AGAIN_BUTTON);
    }
    app.perform(Action::LoginSubmit);
    app.perform(Action::LoginBrowser);
    assert!(commands.try_recv().is_err());
    key(&mut app, KeyCode::Enter);
    assert!(matches!(commands.try_recv(), Ok(MatrixCmd::RetryRestore)));
    // Small screens too.
    app.on_matrix(MatrixEvent::Blocked {
        hold: Hold::Newer,
        reason: "This profile was last used by matrix-rat 9.0.0.".into(),
    });
    let (_, screen) = render(&mut app, 41, 8);
    assert!(screen.contains("Try again"), "{screen}");
    // Where a login by the browser cannot be offered, why is not said: there is none.
    app.set_browser_login_offered(false);
    app.on_matrix(MatrixEvent::Blocked {
        hold: Hold::Newer,
        reason: "This profile was last used by matrix-rat 9.0.0.".into(),
    });
    let (_, screen) = render(&mut app, 80, 24);
    assert!(!screen.contains("needs this page on https"), "{screen}");
}
