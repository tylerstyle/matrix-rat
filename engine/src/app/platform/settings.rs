//! The settings. Some rows are the terminal's alone, some the browser's, and three say something
//! else in the browser. A value in the config file for one that does not count here is read and
//! does nothing. The report of "What the app found here" is in the browser's words too.

use super::{click, of_only, render};
use crate::action::Action;
use crate::app::{App, OsRequest};
use crate::config::{Config, PhoneEnter};
use crate::doctor::Report;
use crate::keymap::ACTIONS;
use crate::matrix::{Notice, SecretStoreMode};
use crate::modal::{Modal, Setting};
use crate::notify::{NotificationPermission, NotifyIcon, NotifyMode};
use crate::palette::{Palette, Target};
use crate::platform::{Apps, Platform};
use crate::probes::{NothingHere, Probes};
use crate::storage::{Key, MemStorage, Storage};
use crate::theme::ColorScheme;
use crate::ui::hit::HitId;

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
