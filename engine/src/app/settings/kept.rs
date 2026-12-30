//! What is changed in the settings menu is written into the settings file, under a name that
//! `config.rs` reads, and the next start has it. And `docs/SETTINGS.md` says of every name in the
//! file where in the menu it is.

use std::collections::BTreeSet;

use ratatui::layout::Rect;

use crate::app::App;
use crate::app::tests::{key, test_probes};
use crate::config::{Config, EVERY_SETTING_CHANGED};
use crate::input::KeyCode;
use crate::modal::{Modal, Setting, SettingKind, SettingsMenu};
use crate::pages;
use crate::platform::Platform;
use crate::storage::{Key, MemStorage, Storage};
use crate::theme::ColorScheme;

/// The setting that the server has to offer first: `app/push/tests.rs` switches it.
const THE_SERVERS: Setting = Setting::PushWhenClosed;

/// The next start of the app with what is stored, where everything can be changed: a page that
/// records and plays, notifications allowed.
fn started(platform: Platform, storage: &MemStorage) -> App {
    let config = Config::load_from(storage).unwrap();
    let mut app = App::new_in_scheme(
        &config,
        Box::new(storage.clone()),
        test_probes(),
        None,
        ColorScheme::Dark,
    );
    app.screen = Rect::new(0, 0, 110, 75);
    app.set_platform(platform);
    app.set_config_stored(true);
    app.set_audio_formats(crate::audio::Formats::ALL);
    app.set_voice_recording_supported(true);
    app.on_notification_permission(crate::notify::NotificationPermission::Granted);
    app
}

/// What stands in the settings file.
fn file(storage: &MemStorage) -> toml_edit::DocumentMut {
    let text = storage.read(&Key::Config).unwrap().unwrap_or_default();
    String::from_utf8(text).unwrap().parse().unwrap()
}

/// The names that the settings file is read by.
fn names() -> Vec<String> {
    let all: toml_edit::DocumentMut = EVERY_SETTING_CHANGED.parse().unwrap();
    all.iter().map(|(name, _)| name.to_owned()).collect()
}

/// Changes the setting in the menu, and looks at the next start: the names in the file that
/// changed with it, or what is wrong.
fn written_by(platform: Platform, setting: Setting) -> Result<Vec<String>, String> {
    let storage = MemStorage::default();
    // A pair of themes, for the three rows that are about one.
    if matches!(
        setting,
        Setting::ThemePairing | Setting::ThemeDark | Setting::ThemeLight
    ) {
        storage.put(&Key::Config, b"theme_dark = \"nord\"\n");
    }
    let mut app = started(platform, &storage);
    let (value, before) = (app.setting_value(setting), file(&storage));
    let menu = SettingsMenu::select_on(setting, app.has_theme_pair(), platform);
    app.modal = Some(Modal::Settings(menu));
    let keys: &[KeyCode] = match setting.kind() {
        SettingKind::Switch => &[KeyCode::Enter],
        SettingKind::Choice => &[KeyCode::Right],
        SettingKind::Text(_) => &[KeyCode::Enter, KeyCode::Char('x'), KeyCode::Enter],
        SettingKind::Page | SettingKind::State => &[],
    };
    for code in keys {
        app.on_event(key(*code));
    }
    app.modal = None;
    let (chosen, after) = (app.setting_value(setting), file(&storage));
    assert_ne!(
        value, chosen,
        "{setting:?} on {platform:?}: nothing changed"
    );

    let known = names();
    let mut changed: Vec<String> = Vec::new();
    for (name, _) in before.iter().chain(after.iter()) {
        let of = |file: &toml_edit::DocumentMut| file.get(name).map(ToString::to_string);
        if of(&before) != of(&after) && !changed.iter().any(|other| other == name) {
            changed.push(name.to_owned());
        }
    }
    if changed.is_empty() {
        return Err(
            "a change in the menu is not written into the settings file. Call \
                    `save_setting` in `App::change_setting` (engine/src/app/settings.rs)"
                .to_owned(),
        );
    }
    if let Some(name) = changed.iter().find(|name| !known.contains(name)) {
        return Err(format!(
            "it is written into the settings file as `{name}`, which `Config` does not read \
             (engine/src/config.rs)"
        ));
    }
    let next = started(platform, &storage).setting_value(setting);
    if next != chosen {
        return Err(format!(
            "it was changed to {chosen:?}, written as {changed:?}, and is {next:?} at the next \
             start. What `save_setting` writes (engine/src/app/settings.rs) has to be what \
             `Config` reads (engine/src/config.rs)"
        ));
    }
    Ok(changed)
}

/// The settings that are a value in the file.
fn values(platform: Platform) -> impl Iterator<Item = Setting> {
    Setting::ALL.into_iter().filter(move |setting| {
        let value = match setting.kind() {
            SettingKind::Switch | SettingKind::Choice | SettingKind::Text(_) => true,
            SettingKind::Page | SettingKind::State => false,
        };
        value && *setting != THE_SERVERS && setting.available_on(platform)
    })
}

#[test]
fn what_is_changed_in_the_menu_is_there_at_the_next_start() {
    let mut wrong = Vec::new();
    for platform in [Platform::Terminal, Platform::Browser] {
        for setting in values(platform) {
            if let Err(why) = written_by(platform, setting) {
                wrong.push(format!("{setting:?} on {platform:?}: {why}"));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

#[test]
fn the_page_of_settings_names_every_setting_and_where_it_is_in_the_menu() {
    let mut program: BTreeSet<(String, String)> = BTreeSet::new();
    for platform in [Platform::Terminal, Platform::Browser] {
        for setting in values(platform) {
            // It has no name in the file: it takes the other two out.
            if setting == Setting::ThemePairing {
                continue;
            }
            // (Where nothing was kept, the test above says so.)
            for name in written_by(platform, setting).unwrap_or_default() {
                program.insert((name, setting.label().to_owned()));
            }
        }
    }
    let by_other_ways = [
        ("push_when_closed", THE_SERVERS.label()),
        // The key-bindings editor writes them.
        ("preset", Setting::Keys.label()),
        ("keys", Setting::Keys.label()),
        // A key does it, no row of the menu.
        ("sidebar_hidden", "(`Ctrl-B`)"),
    ];
    program.extend(by_other_ways.map(|(name, place)| (name.to_owned(), place.to_owned())));
    for name in names() {
        if !program.iter().any(|(there, _)| *there == name) {
            program.insert((name, "file only".to_owned()));
        }
    }

    let mut page = BTreeSet::new();
    for row in pages::rows("SETTINGS.md") {
        let [names, places, _] = row.cells.as_slice() else {
            panic!("docs/SETTINGS.md, {}: a row has three columns", row.under);
        };
        let places: Vec<&str> = places.split(", ").collect();
        for (at, name) in pages::code(names).into_iter().enumerate() {
            let place = places.get(at).or(places.last()).unwrap();
            let name = name.trim_matches(['[', ']']);
            page.insert((name.to_owned(), (*place).to_owned()));
        }
    }
    pages::compare(
        &program,
        &page,
        |(name, place)| {
            format!("docs/SETTINGS.md: write a row for `{name}`, \"In the menu\": {place}")
        },
        |(name, place)| {
            format!("docs/SETTINGS.md: the program has no `{name}` that is in the menu as: {place}")
        },
    );
}
