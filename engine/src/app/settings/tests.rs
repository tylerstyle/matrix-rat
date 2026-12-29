use std::path::PathBuf;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use crate::action::Action;
use crate::app::tests::{click, drawn, find, key, redraw};
use crate::app::{App, question};
use crate::config::Config;
use crate::input::{InputEvent, KeyCode};
use crate::lineedit::LineEdit;
use crate::matrix::{MatrixCmd, MatrixHandle};
use crate::modal::{Modal, Setting, SettingKind, SettingsMenu};
use crate::platform::Platform;
use crate::theme::ColorScheme;
use crate::ui;

/// The setting that removes the metadata of pictures: off until it is turned on, kept
/// in the configuration, and named for what it does in the menu and the palette.
#[test]
fn removing_picture_metadata_is_off_until_it_is_turned_on() {
    let file = std::env::temp_dir().join(format!(
        "matrix-rat-metadata-setting-{}.toml",
        std::process::id()
    ));
    std::fs::write(&file, "# mine\nmouse = false\n").unwrap();
    let started = || {
        let config = Config::load(&file).unwrap();
        let mut app = App::new(&config, std::path::PathBuf::new(), None);
        app.set_config_file(&file);
        app
    };
    let mut app = started();
    let setting = Setting::RemovePictureMetadata;
    assert_eq!(app.setting_value(setting), "off");
    assert_eq!(setting.kind(), SettingKind::Switch);
    app.perform(Action::Setting(setting));
    assert_eq!(app.setting_value(setting), "on");
    assert_eq!(
        app.toast.as_ref().map(|(text, _)| text.as_str()),
        Some("Remove picture metadata: on")
    );
    assert!(Config::load(&file).unwrap().remove_picture_metadata);
    assert!(std::fs::read_to_string(&file).unwrap().contains("# mine"));
    // The next start.
    let mut next = started();
    assert_eq!(next.setting_value(setting), "on");
    next.perform(Action::Setting(setting));
    assert!(!Config::load(&file).unwrap().remove_picture_metadata);

    // A value that is not understood: on, and said so. Turned off here, it is mended.
    std::fs::write(&file, "remove_picture_metadata = \"yes\"\n").unwrap();
    let mut wrong = started();
    assert_eq!(wrong.setting_value(setting), "on");
    assert_eq!(
        wrong.toast.as_ref().map(|(text, _)| text.as_str()),
        Some(
            "Config: the value of `remove_picture_metadata` is not understood; it counts \
             as on"
        )
    );
    wrong.perform(Action::Setting(setting));
    let config = Config::load(&file).unwrap();
    assert!(!config.remove_picture_metadata && config.ignored.is_empty());
    let _ = std::fs::remove_file(&file);
}

/// The settings of the demo, open at `setting`, where everything can be changed: a
/// theme for dark terminals, a page that records and plays, notifications allowed.
fn at_setting(platform: Platform, setting: Setting) -> App {
    let mut app = App::demo();
    app.screen = Rect::new(0, 0, 110, 75);
    app.set_platform(platform);
    app.set_audio_formats(crate::audio::Formats::ALL);
    app.set_voice_recording_supported(true);
    app.on_notification_permission(crate::notify::NotificationPermission::Granted);
    app.theme_dark = Some(app.theme.name.clone());
    let menu = SettingsMenu::select_on(setting, app.has_theme_pair(), platform);
    assert_eq!(menu.current(), setting, "no row on {platform:?}");
    app.modal = Some(Modal::Settings(menu));
    app
}

/// The row of `setting` as it is drawn.
fn setting_row(app: &mut App, setting: Setting) -> String {
    let (width, height) = (app.screen.width, app.screen.height);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    redraw(app, &mut terminal);
    let index = Setting::ALL.iter().position(|s| *s == setting).unwrap();
    let rect = app.hits.rect_of(ui::hit::HitId::Setting(index, 0)).unwrap();
    let buffer = terminal.backend().buffer();
    rect.positions().map(|at| buffer[at].symbol()).collect()
}

/// Every setting there is, as what it says it is ([`Setting::kind`]): how its row is
/// drawn, and what Enter, Space and the arrows do on it.
#[test]
fn every_setting_is_drawn_and_answers_its_keys_as_its_kind_says() {
    let settings = |app: &App| match &app.modal {
        Some(Modal::Settings(menu)) => {
            Some(menu.editing.as_ref().map(|text| text.as_str().to_owned()))
        }
        _ => None,
    };
    let mut seen = 0;
    for platform in [Platform::Terminal, Platform::Browser] {
        for setting in Setting::ALL {
            if !setting.available_on(platform) {
                continue;
            }
            seen += 1;
            let at = format!("{setting:?} on {platform:?}");
            let pressed = |codes: &[KeyCode]| {
                let mut app = at_setting(platform, setting);
                for code in codes {
                    app.on_event(key(*code));
                }
                app
            };
            let row = |codes: &[KeyCode]| setting_row(&mut pressed(codes), setting);
            let value = |codes: &[KeyCode]| pressed(codes).setting_value(setting);
            let (enter, space) = (KeyCode::Enter, KeyCode::Char(' '));
            let (left, right) = (KeyCode::Left, KeyCode::Right);
            let first = value(&[]);
            match setting.kind() {
                SettingKind::Switch => {
                    let on = |codes: &[KeyCode]| match (
                        row(codes).contains("● "),
                        row(codes).contains("○ "),
                    ) {
                        (true, false) => true,
                        (false, true) => false,
                        _ => panic!("{at}: {}", row(codes)),
                    };
                    // Goes through the browser and the server, which the demo has not
                    // (`app::push`).
                    if setting == Setting::PushWhenClosed {
                        assert!(!on(&[]));
                        continue;
                    }
                    for code in [enter, space, left] {
                        assert_ne!(on(&[code]), on(&[]), "{at}: {code:?}");
                        assert_eq!(value(&[code, code]), first, "{at}: {code:?}");
                        for codes in [&[][..], &[code][..]] {
                            // What is on says it in other words here.
                            let says = match setting {
                                Setting::SearchHistory => "3 months",
                                Setting::Notifications if platform.is_browser() => "allowed",
                                _ => "on",
                            };
                            let says = if on(codes) { says } else { "off" };
                            assert_eq!(value(codes), says, "{at}: {codes:?}");
                        }
                    }
                }
                SettingKind::Choice => {
                    let drawn = row(&[]);
                    assert!(drawn.contains('◂') && drawn.contains('▸'), "{at}: {drawn}");
                    assert_ne!(value(&[right]), first, "{at}");
                    assert_eq!(value(&[right, left]), first, "{at}");
                    for code in [enter, space] {
                        // A number has no next one: only the arrows step it.
                        let next = match setting {
                            Setting::SidebarWidth | Setting::TextSize => first.clone(),
                            _ => value(&[right]),
                        };
                        assert_eq!(value(&[code]), next, "{at}: {code:?}");
                    }
                }
                SettingKind::Text(typed) => {
                    for code in [enter, space] {
                        let app = pressed(&[code]);
                        assert_eq!(settings(&app), Some(Some(app.setting_text(typed))), "{at}");
                    }
                    for code in [left, right] {
                        assert_eq!(settings(&pressed(&[code])), Some(None), "{at}");
                    }
                    // What is typed is that setting's and no other's.
                    let app = pressed(&[enter, KeyCode::Char('x'), enter]);
                    assert_eq!(settings(&app), Some(None), "{at}");
                    for other in Setting::ALL {
                        if let SettingKind::Text(other) = other.kind() {
                            let mut wanted = pressed(&[]).setting_text(other);
                            if other == typed {
                                wanted.push('x');
                            }
                            assert_eq!(app.setting_text(other), wanted, "{at}: {other:?}");
                        }
                    }
                }
                kind @ (SettingKind::Page | SettingKind::State) => {
                    assert_eq!(first == "Enter to view", kind == SettingKind::Page, "{at}");
                    for code in [left, right] {
                        let app = pressed(&[code]);
                        assert_eq!(settings(&app), Some(None), "{at}: {code:?}");
                        assert!(app.toast.is_none(), "{at}: {code:?}");
                    }
                    for code in [enter, space] {
                        let app = pressed(&[code]);
                        match setting {
                            // There is no more to it than its row.
                            Setting::Connection => {
                                assert_eq!(settings(&app), Some(None));
                                assert!(app.toast.is_none());
                            }
                            // Or it is said why not: the demo has no account.
                            _ => assert!(
                                settings(&app).is_none() || app.toast.is_some(),
                                "{at}: {code:?}"
                            ),
                        }
                    }
                }
            }
        }
    }
    // Each at least once, most on both.
    assert!(seen > Setting::ALL.len());
}

/// The same settings chosen in the palette: a value changes at once, the rest opens.
#[test]
fn every_setting_chosen_in_the_palette_does_what_its_kind_says() {
    for platform in [Platform::Terminal, Platform::Browser] {
        for setting in Setting::ALL {
            if !setting.available_on(platform) {
                continue;
            }
            let at = format!("{setting:?} on {platform:?}");
            let mut app = at_setting(platform, setting);
            app.modal = None;
            let first = app.setting_value(setting);
            app.perform(Action::Setting(setting));
            let open = match &app.modal {
                Some(Modal::Settings(menu)) => Some((menu.current(), menu.editing.is_some())),
                _ => None,
            };
            match setting.kind() {
                // What came of it is said later (`app::push`).
                SettingKind::Switch if setting == Setting::PushWhenClosed => {}
                SettingKind::Switch | SettingKind::Choice => {
                    assert_eq!(open, None, "{at}");
                    assert_ne!(app.setting_value(setting), first, "{at}");
                }
                SettingKind::Text(_) => assert_eq!(open, Some((setting, true)), "{at}"),
                // Read in its row.
                SettingKind::State if setting == Setting::Connection => {
                    assert_eq!(open, Some((setting, false)));
                }
                SettingKind::Page | SettingKind::State => {
                    assert_eq!(open, None, "{at}");
                    assert!(app.modal.is_some() || app.toast.is_some(), "{at}");
                }
            }
        }
    }
}

/// What the file says is there from the start: with one that changes every setting,
/// each says something else than without a file.
#[test]
fn every_setting_of_the_file_is_the_apps_from_the_start() {
    let started = |config: &Config, platform: Platform| {
        assert!(config.ignored.is_empty());
        let mut app = App::new_in_scheme(
            config,
            Box::new(crate::storage::MemStorage::default()),
            Box::new(crate::probes::NothingHere),
            None,
            ColorScheme::Dark,
        );
        app.set_platform(platform);
        app.set_audio_formats(crate::audio::Formats::ALL);
        app.set_voice_recording_supported(true);
        app.on_notification_permission(crate::notify::NotificationPermission::Granted);
        app
    };
    let changed = crate::config::EVERY_SETTING_CHANGED.replace("\"desktop\"", "\"off\"");
    let changed = Config::parse(&changed).unwrap();
    for platform in [Platform::Terminal, Platform::Browser] {
        let before = started(&Config::default(), platform);
        let after = started(&changed, platform);
        for setting in Setting::ALL {
            let of_the_file = match setting.kind() {
                SettingKind::Switch | SettingKind::Choice | SettingKind::Text(_) => true,
                SettingKind::Page | SettingKind::State => false,
            };
            if !of_the_file || !setting.available_on(platform) {
                continue;
            }
            // Its row says what the server offers.
            if setting == Setting::PushWhenClosed {
                assert_eq!((before.push.wanted, after.push.wanted), (false, true));
                continue;
            }
            assert_ne!(
                before.setting_value(setting),
                after.setting_value(setting),
                "{setting:?} on {platform:?}"
            );
        }
    }
}

#[test]
fn settings_menu_by_keyboard_and_mouse() {
    let dir = std::env::temp_dir().join(format!("matrix-rat-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.toml");
    std::fs::write(&file, "# mine\nsidebar_width = 30\n").unwrap();
    let (mut app, mut terminal) = drawn();
    app.set_config_file(&file);

    app.on_event(key(KeyCode::F(2)));
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    redraw(&mut app, &mut terminal);
    find(&terminal, "Appearance");
    // Theme is selected first: → picks the next one and saves it.
    let before = app.theme.name.clone();
    app.on_event(key(KeyCode::Right));
    assert_ne!(app.theme.name, before);
    assert_eq!(Config::load(&file).unwrap().theme, app.theme.name);
    app.on_event(key(KeyCode::Left));
    assert_eq!(app.theme.name, before);

    // Slot rows start hidden behind "Follow dark/light", so Down skips straight to width.
    find(&terminal, "Follow dark/light");
    assert!(!format!("{}", terminal.backend()).contains("Dark theme"));
    app.on_event(key(KeyCode::Down));
    assert_eq!(app.setting_value(Setting::ThemePairing), "off");
    app.on_event(key(KeyCode::Down));
    assert_eq!(
        app.sidebar.width,
        app.setting_value(Setting::SidebarWidth)
            .parse::<u16>()
            .unwrap()
    );
    app.on_event(key(KeyCode::Up));

    // Enabling pairing reveals Dark theme and Light theme slots.
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.setting_value(Setting::ThemePairing), "on");
    redraw(&mut app, &mut terminal);
    find(&terminal, "Dark theme");
    find(&terminal, "Light theme");

    // Dark theme and Light theme slots cycle through (unset) + themes and clean
    // up config keys when returned to (unset) or when Follow dark/light is turned off.
    app.on_event(key(KeyCode::Down));
    assert_eq!(app.setting_value(Setting::ThemeDark), "(unset)");
    app.on_event(key(KeyCode::Right));
    assert_ne!(app.setting_value(Setting::ThemeDark), "(unset)");
    assert!(Config::load(&file).unwrap().theme_dark.is_some());
    app.on_event(key(KeyCode::Left));
    assert_eq!(app.setting_value(Setting::ThemeDark), "(unset)");
    assert!(Config::load(&file).unwrap().theme_dark.is_none());
    app.on_event(key(KeyCode::Right));
    assert!(Config::load(&file).unwrap().theme_dark.is_some());

    app.on_event(key(KeyCode::Down));
    assert_eq!(app.setting_value(Setting::ThemeLight), "(unset)");
    app.on_event(key(KeyCode::Right));
    assert_ne!(app.setting_value(Setting::ThemeLight), "(unset)");
    assert!(Config::load(&file).unwrap().theme_light.is_some());
    app.on_event(key(KeyCode::Left));
    assert_eq!(app.setting_value(Setting::ThemeLight), "(unset)");
    assert!(Config::load(&file).unwrap().theme_light.is_none());

    // Turning Follow dark/light off removes configured slot keys, restores base Theme,
    // and hides the two slot rows again.
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Up));
    app.on_event(key(KeyCode::Char(' ')));
    assert_eq!(app.setting_value(Setting::ThemePairing), "off");
    assert_eq!(app.theme.name, before);
    assert!(Config::load(&file).unwrap().theme_dark.is_none());
    redraw(&mut app, &mut terminal);
    assert!(!format!("{}", terminal.backend()).contains("Dark theme"));

    // Width, then the switches.
    app.on_event(key(KeyCode::Down));
    let width = app.sidebar.width;
    app.on_event(key(KeyCode::Right));
    assert_eq!(app.sidebar.width, width + 2);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.sidebar.width, width + 2);
    // Room previews: a second line per room in the list.
    app.on_event(key(KeyCode::Down));
    let rows = app.sidebar_rows().len();
    app.on_event(key(KeyCode::Enter));
    assert!(app.room_previews);
    assert!(app.sidebar_rows().len() > rows);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.sidebar_rows().len(), rows);
    // The rooms bar: off, and on again.
    app.on_event(key(KeyCode::Down));
    assert!(app.rooms_bar);
    app.on_event(key(KeyCode::Enter));
    assert!(!app.rooms_bar);
    assert!(!Config::load(&file).unwrap().rooms_bar);
    app.on_event(key(KeyCode::Enter));
    assert!(app.rooms_bar);
    // Link previews: off, unencrypted rooms, all rooms, round; arrows go both ways.
    app.on_event(key(KeyCode::Down));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::Off);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::Unencrypted);
    app.on_event(key(KeyCode::Right));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::All);
    app.on_event(key(KeyCode::Right));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::Off);
    app.on_event(key(KeyCode::Left));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::All);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.link_previews, crate::config::LinkPreviews::Off);
    // Date style: 16 Dec, 16.12.25, 2025-12-16, 12/16/25, off, round; arrows go
    // both ways; the file has it.
    {
        use crate::dates::DateStyle;
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.date_style, DateStyle::DayMonth);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.date_style, DateStyle::Dotted);
        assert_eq!(Config::load(&file).unwrap().date_style, DateStyle::Dotted);
        app.on_event(key(KeyCode::Right));
        app.on_event(key(KeyCode::Right));
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.date_style, DateStyle::Off);
        assert_eq!(app.setting_value(Setting::DateStyle), "off");
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.date_style, DateStyle::DayMonth);
        app.on_event(key(KeyCode::Left));
        assert_eq!(app.date_style, DateStyle::Off);
        assert_eq!(Config::load(&file).unwrap().date_style, DateStyle::Off);
        app.on_event(key(KeyCode::Right));
        assert_eq!(Config::load(&file).unwrap().date_style, DateStyle::DayMonth);
    }
    // Skin tone sits right under Date style in Appearance and saves live.
    {
        use crate::emoji::SkinTone;
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.skin_tone, SkinTone::Default);
        assert_eq!(app.setting_value(Setting::SkinTone), "👋 Default");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.skin_tone, SkinTone::Light);
        assert_eq!(app.setting_value(Setting::SkinTone), "👋🏻 Light");
        assert_eq!(Config::load(&file).unwrap().skin_tone, SkinTone::Light);
        app.on_event(key(KeyCode::Left));
        assert_eq!(app.skin_tone, SkinTone::Default);
        assert_eq!(Config::load(&file).unwrap().skin_tone, SkinTone::Default);
    }
    // Big emoji: on, off, on again.
    app.on_event(key(KeyCode::Down));
    assert!(app.big_emoji);
    app.on_event(key(KeyCode::Enter));
    assert!(!app.big_emoji);
    assert_eq!(app.setting_value(Setting::BigEmoji), "off");
    assert!(!Config::load(&file).unwrap().big_emoji);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(app.big_emoji);
    assert!(Config::load(&file).unwrap().big_emoji);
    // Animated pictures: auto, on click, off, round.
    {
        use crate::config::AnimatedImages;
        app.on_event(key(KeyCode::Down));
        assert_eq!(app.setting_value(Setting::AnimatedImages), "auto");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.animated_images, AnimatedImages::Click);
        assert_eq!(app.setting_value(Setting::AnimatedImages), "on click");
        assert_eq!(
            Config::load(&file).unwrap().animated_images,
            AnimatedImages::Click
        );
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.animated_images, AnimatedImages::Off);
        app.on_event(key(KeyCode::Right));
        assert_eq!(app.animated_images, AnimatedImages::Auto);
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Right));
        assert_eq!(
            Config::load(&file).unwrap().animated_images,
            AnimatedImages::Auto
        );
    }
    app.on_event(key(KeyCode::Down));
    app.on_event(key(KeyCode::Enter));
    assert!(!app.mouse);
    app.on_event(key(KeyCode::Char(' ')));
    assert!(app.mouse);

    // By mouse: a click on a row flips its switch.
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "Read receipts");
    app.on_event(click(col, row));
    assert!(!app.read_receipts);
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "▸");
    let theme = app.theme.name.clone();
    app.on_event(click(col, row));
    assert_ne!(app.theme.name, theme);

    let saved = Config::load(&file).unwrap();
    assert_eq!(saved.sidebar_width, width + 2);
    assert!(saved.mouse && !saved.read_receipts);
    assert!(std::fs::read_to_string(&file).unwrap().contains("# mine"));

    // Logging out asks twice; the demo has no account, so it only says so. The
    // last rows are below the edge of a window this low: the menu scrolls to them.
    while !matches!(&app.modal, Some(Modal::Settings(menu)) if menu.current() == Setting::Logout) {
        app.on_event(key(KeyCode::Up));
    }
    redraw(&mut app, &mut terminal);
    let (col, row) = find(&terminal, "Log out");
    app.on_event(click(col, row));
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    assert!(app.toast.is_some());

    // "Key bindings" opens the key-bindings editor; the backdrop closes popups.
    // (Up from "Log out": ignored users, key backup, sessions, encryption, profile,
    // what the app found, keys.)
    for _ in 0..7 {
        app.on_event(key(KeyCode::Up));
    }
    app.on_event(key(KeyCode::Enter));
    assert!(matches!(app.modal, Some(Modal::Keybinds(_))) && !app.help_open);
    app.on_event(key(KeyCode::Esc));
    assert!(app.modal.is_none());
    app.on_event(key(KeyCode::F(2)));
    redraw(&mut app, &mut terminal);
    app.on_event(click(0, 0));
    assert!(app.modal.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn settings_enter_while_selected_offscreen_only_reveals_it() {
    let mut app = App::demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    app.modal = Some(Modal::Settings(SettingsMenu::for_platform(
        false,
        crate::platform::Platform::Browser,
    )));
    let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
    let initial_theme = app.theme.name.clone();
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.current() == Setting::Theme && menu.selected_visible
    ));

    // Swipe down so Theme scrolls out of view; Enter only reveals it without changing it.
    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: 20,
    });
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if !menu.selected_visible
    ));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.theme.name, initial_theme);
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.selected_visible
    ));

    // Same for Right: first press reveals, second press changes.
    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: 20,
    });
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if !menu.selected_visible
    ));
    app.on_event(key(KeyCode::Right));
    assert_eq!(app.theme.name, initial_theme);
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.selected_visible
    ));
    app.on_event(key(KeyCode::Right));
    assert_ne!(app.theme.name, initial_theme);

    // Log out offscreen: first Enter only reveals it, second asks, third logs out.
    let (handle, mut rx) = MatrixHandle::for_test();
    let mut app = App::new(&Config::default(), PathBuf::new(), Some(handle));
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    app.modal = Some(Modal::Settings(SettingsMenu::select_on(
        Setting::Logout,
        false,
        crate::platform::Platform::Browser,
    )));
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.current() == Setting::Logout && menu.selected_visible
    ));
    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: -200,
    });
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if !menu.selected_visible
    ));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.window_asks(), None);
    assert!(rx.try_recv().is_err());
    redraw(&mut app, &mut terminal);
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.selected_visible
    ));
    assert_eq!(app.window_asks(), None);
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.window_asks(), Some(question::About::Logout));
    let mut sent_logout = false;
    while let Ok(cmd) = rx.try_recv() {
        if matches!(cmd, MatrixCmd::Logout) {
            sent_logout = true;
        }
    }
    assert!(!sent_logout, "first visible Enter must only ask");
    redraw(&mut app, &mut terminal);
    app.on_event(key(KeyCode::Enter));
    while let Ok(cmd) = rx.try_recv() {
        if matches!(cmd, MatrixCmd::Logout) {
            sent_logout = true;
        }
    }
    assert!(sent_logout, "second visible Enter did not send Logout");
}

#[test]
fn settings_swipe_scrolls_by_visual_row_without_wrapping() {
    let mut app = App::demo();
    app.set_platform(crate::platform::Platform::Browser);
    app.set_key_bar(true);
    app.modal = Some(Modal::Settings(SettingsMenu::for_platform(
        false,
        crate::platform::Platform::Browser,
    )));
    let mut terminal = Terminal::new(TestBackend::new(41, 23)).unwrap();
    let draw_text = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
        redraw(app, terminal);
        let buf = terminal.backend().buffer();
        (0..23)
            .map(|y| (0..41).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let initial = draw_text(&mut app, &mut terminal);
    assert!(initial.contains("Theme"), "{initial}");

    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: 1,
    });
    let _ = draw_text(&mut app, &mut terminal);
    match &app.modal {
        Some(Modal::Settings(menu)) => assert_eq!(menu.scroll, 1),
        other => panic!("expected settings modal: {other:?}"),
    }

    // Swiping far down clamps at the bottom and never wraps back to Theme.
    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: 200,
    });
    let bottom = draw_text(&mut app, &mut terminal);
    assert!(bottom.contains("Log out"), "{bottom}");
    assert!(!bottom.contains("Appearance"), "{bottom}");

    // Pressing Down reveals the selected setting again.
    app.on_event(key(KeyCode::Down));
    let after_down = draw_text(&mut app, &mut terminal);
    let selected_label = match &app.modal {
        Some(Modal::Settings(menu)) => {
            assert!(
                menu.scroll < 10,
                "expected scroll near top, got {}",
                menu.scroll
            );
            menu.current().label()
        }
        other => panic!("expected settings modal: {other:?}"),
    };
    assert!(after_down.contains(selected_label), "{after_down}");

    // Swiping far up clamps cleanly at 0.
    app.on_event(InputEvent::Scroll {
        column: 20,
        row: 10,
        lines: -200,
    });
    let _ = draw_text(&mut app, &mut terminal);
    match &app.modal {
        Some(Modal::Settings(menu)) => assert_eq!(menu.scroll, 0),
        other => panic!("expected settings modal: {other:?}"),
    }
}

#[test]
fn setting_text_edit_only_writes_download_dir_for_download_dir() {
    let mut app = App::demo();
    app.download_dir = "/tmp/original-downloads".to_owned();

    // Editing DownloadDir writes download_dir as before.
    app.perform_setting(Setting::DownloadDir);
    let Some(Modal::Settings(menu)) = &mut app.modal else {
        panic!("expected settings modal");
    };
    assert_eq!(
        menu.editing.as_ref().map(LineEdit::as_str),
        Some("/tmp/original-downloads")
    );
    menu.editing = Some(LineEdit::from("/tmp/new-downloads"));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.download_dir, "/tmp/new-downloads");
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.editing.is_none()
    ));

    // Submitting text on a non-text setting must not fall through into download_dir.
    let mut menu = SettingsMenu::select(Setting::Theme, app.has_theme_pair());
    menu.editing = Some(LineEdit::from("/tmp/wrong-setting"));
    app.modal = Some(Modal::Settings(menu));
    app.on_event(key(KeyCode::Enter));
    assert_eq!(app.download_dir, "/tmp/new-downloads");
    assert!(matches!(
        &app.modal,
        Some(Modal::Settings(menu)) if menu.editing.is_none()
    ));
}
