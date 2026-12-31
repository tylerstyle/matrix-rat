//! The settings: in a window of full width every hint is whole in its two lines, on a phone long
//! hints and values wrap, and those that are typed stay on one line, so that nothing moves
//! meanwhile. The help on a phone's width is looked at here too, in the test that both share.

use super::*;

#[test]
fn settings_menu() {
    let mut app = App::demo();
    render(&mut app, 100, 30);
    app.perform(Action::OpenSettings);
    insta::assert_snapshot!(render(&mut app, 100, 30));
    // A low window drops the blank lines but keeps every row.
    insta::assert_snapshot!("settings_menu_low", render(&mut app, 70, 18));
}

#[test]
fn settings_on_a_small_terminal_keep_the_hint_and_say_what_is_out_of_sight() {
    use crate::modal::Modal;
    let mut app = App::demo();
    render(&mut app, 80, 24);
    app.perform(Action::OpenSettings);
    // With the dark and light slots shown there are more rows than lines.
    if let Some(Modal::Settings(menu)) = &mut app.modal {
        menu.show_theme_pair = true;
    }
    let top = render(&mut app, 80, 24);
    // The hint of the selected row is there, and a mark for rows further down.
    assert!(top.contains("▼"), "{top}");
    assert!(!top.contains("▲"), "{top}");
    let hint = match &app.modal {
        Some(Modal::Settings(menu)) => menu.current().hint_with(app.platform, &app.keymap),
        _ => panic!("no settings"),
    };
    let first_words: String = hint
        .split_whitespace()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        top.contains(&first_words),
        "hint missing: {first_words}\n{top}"
    );
    insta::assert_snapshot!("settings_small_top", top);
    // At the last row: Log out is in view, the mark points up, and asking to
    // confirm fits its column.
    if let Some(Modal::Settings(menu)) = &mut app.modal {
        menu.go(crate::lists::Move::Up);
    }
    app.set_window_asks(Some(About::Logout));
    let bottom = render(&mut app, 80, 24);
    assert!(bottom.contains("▲") && !bottom.contains("▼"), "{bottom}");
    assert!(
        bottom.contains("Enter again logs out · Esc stays"),
        "{bottom}"
    );
    insta::assert_snapshot!("settings_small_bottom", bottom);
}

#[test]
fn the_setting_for_animated_pictures_and_its_hint_fit_a_low_and_a_narrow_window() {
    use crate::modal::{Modal, Setting};
    for width in [80, 41] {
        let mut app = App::demo();
        render(&mut app, width, 24);
        app.perform(Action::OpenSettings);
        let Some(Modal::Settings(menu)) = &mut app.modal else {
            panic!("no settings");
        };
        let steps = Setting::ALL.len();
        let reached = (0..steps).any(|_| {
            menu.go(crate::lists::Move::Down);
            menu.current() == Setting::AnimatedImages
        });
        assert!(reached);
        insta::assert_snapshot!(
            format!("settings_animated_pictures_{width}x24"),
            render(&mut app, width, 24)
        );
    }
}

/// The user's name is drawn as a name, whatever it begins with.
#[test]
fn a_name_that_begins_like_a_state_is_not_drawn_as_one() {
    use crate::modal::{Modal, Setting, SettingsMenu};
    use crate::theme::Role;
    for name in ["Alice", "notker", "signed outsider"] {
        let mut app = App::demo();
        app.user_id = Some("@alice:example.org".into());
        app.own_profile = Some(crate::matrix::OwnProfile {
            display_name: Some(name.into()),
            avatar: None,
            room_names: Default::default(),
        });
        app.modal = Some(Modal::Settings(SettingsMenu::select(
            Setting::Encryption,
            false,
        )));
        let (width, height) = (100, 70);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let index = Setting::ALL
            .iter()
            .position(|setting| *setting == Setting::Profile)
            .unwrap();
        let row = app
            .hits
            .rect_of(super::hit::HitId::Setting(index, 0))
            .unwrap();
        let text = cells_text(buffer, row.y, row.x..row.right());
        let at = row.x + text.find(name).expect("the name") as u16;
        assert_eq!(
            Some(buffer[(at, row.y)].fg),
            app.theme.style(Role::Text).fg,
            "{name}"
        );
    }
}

/// Each of the encryption row's texts: red for what the user has to do about it, grey for
/// the rest, on its line and where it is wrapped. The words name neither.
#[test]
fn the_encryption_row_is_red_for_everything_that_needs_doing() {
    use crate::matrix::{DeviceTrust, Identity, RecoveryStatus, Security};
    use crate::modal::{Modal, Setting, SettingsMenu};
    use crate::theme::Role;
    let verified = Security {
        identity: Identity::Present,
        device: DeviceTrust::Verified,
        signing_keys: true,
        ..Security::default()
    };
    let unverified = Security {
        device: DeviceTrust::Unverified,
        ..verified
    };
    let rows = [
        (None, "unknown", Role::Muted),
        (Some(Security::default()), "checking…", Role::Muted),
        (Some(verified), "this device is verified", Role::Muted),
        (
            Some(Security {
                identity: Identity::Missing,
                ..unverified
            }),
            "not set up, Enter to set up",
            Role::Error,
        ),
        (
            Some(Security {
                other_devices: true,
                ..unverified
            }),
            "not verified, Enter to verify",
            Role::Error,
        ),
        (
            Some(Security {
                recovery: RecoveryStatus::NotSetUp,
                ..unverified
            }),
            "not verified, Enter for details",
            Role::Error,
        ),
        (
            Some(Security {
                replaced: true,
                ..unverified
            }),
            "your identity was replaced, Enter for details",
            Role::Error,
        ),
        (
            Some(Security {
                signing_keys: false,
                ..verified
            }),
            "verified, but without the signing keys, Enter to fix",
            Role::Error,
        ),
    ];
    let index = Setting::ALL
        .iter()
        .position(|setting| *setting == Setting::Encryption)
        .unwrap();
    for (security, text, role) in rows {
        for width in [100, 40] {
            let mut app = App::demo();
            app.verify.security = security;
            assert_eq!(app.setting_value(Setting::Encryption), text);
            app.modal = Some(Modal::Settings(SettingsMenu::select(
                Setting::Logout,
                false,
            )));
            let mut terminal = Terminal::new(TestBackend::new(width, 90)).unwrap();
            terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
            let buffer = terminal.backend().buffer();
            let row = app
                .hits
                .rect_of(super::hit::HitId::Setting(index, 0))
                .unwrap();
            // Its last word, wherever that is: on the row, or on the lines below it.
            let last = text.rsplit(' ').next().unwrap();
            let (x, y) = (row.y..row.y + 4)
                .find_map(|y| {
                    let line = cells_text(buffer, y, row.x..row.right());
                    line.find(last)
                        .map(|at| (row.x + crate::text::width(&line[..at]) as u16, y))
                })
                .unwrap_or_else(|| panic!("{text}\n{}", render(&mut app, width, 90)));
            assert_eq!(
                buffer[(x, y)].fg,
                app.theme.style(role).fg.unwrap(),
                "{text}, {width} wide"
            );
        }
    }
}

/// Every hint the settings can show is whole in the two lines it has, as ratatui
/// wraps it in the box at its full width: down to its last words, which are often
/// what leaves the machine or how a value is cleared.
#[test]
fn every_settings_hint_is_whole_in_its_two_lines() {
    use crate::modal::{Modal, Setting, SettingsMenu};
    // Room for the box at its full width and every row: the hint gets its two
    // lines.
    let (width, height) = (100, 70);
    let mut checked = 0;
    for show_theme_pair in [false, true] {
        for setting in Setting::ALL {
            let menu = SettingsMenu::select(setting, show_theme_pair);
            if !menu.shows(setting) {
                continue;
            }
            let mut app = App::demo();
            app.modal = Some(Modal::Settings(menu));
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
            let buffer = terminal.backend().buffer();
            let text = |y: u16, xs: std::ops::Range<u16>| -> String { cells_text(buffer, y, xs) };
            // The box: its top border carries the title.
            let (top, left) = (0..height)
                .find_map(|y| {
                    (0..width - 10)
                        .find(|&x| text(y, x..x + 10) == "╭ Settings")
                        .map(|x| (y, x))
                })
                .expect("the settings box");
            let right = (left + 1..width)
                .find(|&x| buffer[(x, top)].symbol() == "╮")
                .expect("its right corner");
            let bottom = (top + 1..height)
                .find(|&y| buffer[(left, y)].symbol() == "╰")
                .expect("its bottom");
            assert_eq!(right - left + 1, 62, "the box at its full width");
            // What is inside, row by row; the hint is at the end.
            let inside = (top + 1..bottom)
                .map(|y| text(y, left + 1..right).trim().to_owned())
                .filter(|row| !row.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let hint = setting.hint_with(app.platform, &app.keymap);
            assert!(
                inside.ends_with(&*hint),
                "{setting:?}: {hint}\n{}",
                render(&mut app, width, height)
            );
            checked += 1;
        }
    }
    // The terminal hides the rows only the browser offers.
    let of_the_terminal = Setting::ALL
        .iter()
        .filter(|setting| setting.available_on(crate::platform::Platform::Terminal));
    assert_eq!(checked, of_the_terminal.count() * 2 - 2);
    assert!(Setting::SummaryCommand.hint().contains("(/catchup N)"));
    // Also verify browser-specific hints fit cleanly inside the two hint lines.
    for setting in [
        Setting::Notifications,
        Setting::WindowTitle,
        Setting::Doctor,
        Setting::Connection,
        Setting::KeyBackup,
        Setting::PhoneEnter,
        Setting::RecordVoice,
    ] {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        let menu = SettingsMenu::select_on(setting, false, crate::platform::Platform::Browser);
        app.modal = Some(Modal::Settings(menu));
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        let text = |y: u16, xs: std::ops::Range<u16>| -> String { cells_text(buffer, y, xs) };
        let (top, left) = (0..height)
            .find_map(|y| {
                (0..width - 10)
                    .find(|&x| text(y, x..x + 10) == "╭ Settings")
                    .map(|x| (y, x))
            })
            .expect("the settings box");
        let right = (left + 1..width)
            .find(|&x| buffer[(x, top)].symbol() == "╮")
            .expect("its right corner");
        let bottom = (top + 1..height)
            .find(|&y| buffer[(left, y)].symbol() == "╰")
            .expect("its bottom");
        let inside = (top + 1..bottom)
            .map(|y| text(y, left + 1..right).trim().to_owned())
            .filter(|row| !row.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let hint = setting.hint_with(crate::platform::Platform::Browser, &app.keymap);
        assert!(
            inside.ends_with(&*hint),
            "browser {setting:?}: {hint}\n{}",
            render(&mut app, width, height)
        );
    }
}

#[test]
fn phone_preview4_help_and_settings_wrapping() {
    use super::HitId;
    use crate::matrix::{BackupStatus, DeviceTrust, Identity, RecoveryStatus, Security};
    use crate::modal::{Modal, Setting, SettingsMenu};
    use crate::notify::{NotificationPermission, NotifyMode};

    let make_phone = || {
        let mut app = App::demo();
        app.set_platform(crate::platform::Platform::Browser);
        app.set_coarse_pointer(true);
        app.set_key_bar(true);
        app
    };

    let extract_popup_body = |rendered: &str| -> Vec<String> {
        let mut out = Vec::new();
        let mut inside = false;
        for raw in rendered.lines() {
            let row = raw
                .split_once("\" Hidden by")
                .map_or(raw, |(head, _)| head)
                .trim_matches('"');
            if !inside {
                if row.contains("╭ Keys") || row.contains("╭ Settings") {
                    inside = true;
                }
                continue;
            }
            if row.contains('╰') && (row.contains("Esc to close") || row.contains("Esc close")) {
                break;
            }
            let chars: Vec<char> = row.chars().collect();
            if chars.len() > 4 {
                let inner: String = chars[2..chars.len() - 2].iter().collect();
                out.push(inner.trim().to_owned());
            }
        }
        out
    };

    // Item 1: Help wraps long descriptions onto indented continuation lines at 41 and
    // 36 cols so nothing is cut at the right edge while scrolling works as before.
    for width in [41u16, 36] {
        let mut app = make_phone();
        app.help_open = true;
        let mut all_visible_lines = Vec::new();
        for scroll in (0..=40).step_by(8) {
            app.help_lines.scroll = scroll;
            let v = render(&mut app, width, 36);
            all_visible_lines.extend(extract_popup_body(&v));
        }
        let joined = all_visible_lines.join(" ");
        for expected in [
            "Close, cancel or go back",
            "Newest room with notifications",
            "Next space (then all rooms)",
            "Hide or show the room list",
        ] {
            assert!(
                joined.contains(expected),
                "Help at {width} cols cut description {expected:?}"
            );
        }
        for cut in [
            "Close, cancel or go bac",
            "Newest room with notifi",
            "Next space (then all ro",
            "Hide or show the room l",
        ] {
            assert!(
                !all_visible_lines.iter().any(|l| l.ends_with(cut)),
                "Help at {width} cols must not cut {cut:?}"
            );
        }
    }

    // Item 2: Settings drops inline "Enter to view" when it does not fit and wraps
    // long values (Theme, Notifications + Allow, Encryption, Key backup, Logout) onto
    // indented continuation lines with nothing cut at 41 and 36 cols.
    for width in [41u16, 36] {
        let mut app = make_phone();
        app.user_id = Some("@alice:localhost".to_owned());
        app.notify_mode = NotifyMode::Auto;
        app.notification_permission = NotificationPermission::Default;
        app.verify.security = Some(Security {
            device: DeviceTrust::Unverified,
            identity: Identity::Missing,
            replaced: false,
            signing_keys: false,
            master_key: false,
            other_devices: false,
            devices: 1,
            recovery: RecoveryStatus::NotSetUp,
            backup: BackupStatus::Inactive,
            own_keys: crate::matrix::OwnKeys::There,
        });

        // Bottom/account view: Notification keywords, What the app found, Encryption,
        // Sessions, Key backup, Ignored users, Log out.
        let menu = SettingsMenu::select_on(Setting::Logout, false, app.platform);
        app.modal = Some(Modal::Settings(menu));
        let v = render(&mut app, width, 36);
        let modal_lines = extract_popup_body(&v);
        assert!(
            !modal_lines.is_empty(),
            "expected Settings popup rows at {width} cols:\n{v}"
        );
        for line in &modal_lines {
            assert!(
                !line.contains('…'),
                "Settings row must not truncate with ellipsis at {width} cols: {line:?}\n{v}"
            );
            assert!(
                !line.contains("Enter to vi"),
                "Settings must drop inline Enter to view when narrow at {width} cols:\n{v}"
            );
        }
        let flat = modal_lines.join(" ");
        assert!(
            flat.contains("not set up, Enter to set up"),
            "Encryption value must wrap completely at {width} cols:\n{v}"
        );
        // Key backup: "not set up" whole, besides the Encryption row's.
        assert!(
            flat.matches("not set up").count() >= 2,
            "Key backup value must show completely at {width} cols:\n{v}"
        );
        assert!(
            flat.contains("@alice:localhost"),
            "Logout account must wrap completely at {width} cols:\n{v}"
        );
        insta::assert_snapshot!(format!("phone_settings_{width}"), v);

        // Enabled Playback speed row on phone widths (when browser supports audio).
        let mut speed_app = App::demo();
        speed_app.set_platform(crate::platform::Platform::Browser);
        speed_app.set_audio_formats(crate::audio::Formats::ALL);
        let speed_menu = SettingsMenu::select_on(Setting::PlaybackSpeed, false, speed_app.platform);
        speed_app.modal = Some(Modal::Settings(speed_menu));
        let speed_v = render(&mut speed_app, width, 24);
        assert!(
            speed_v.contains("Playback speed") && speed_v.contains("◂ 1× ▸"),
            "enabled Playback speed row must render cleanly at {width} cols:\n{speed_v}"
        );
        insta::assert_snapshot!(format!("phone_settings_speed_{width}"), speed_v);

        // Top view: Theme and Notifications wrap cleanly and keep interactive hit targets.
        // Height 44 keeps both visible at 36 cols now that Animated pictures is exposed.
        let top_h = 44;
        let top_menu = SettingsMenu::select_on(Setting::Notifications, false, app.platform);
        app.modal = Some(Modal::Settings(top_menu));
        let top_v = render(&mut app, width, top_h);
        assert!(
            top_v.contains("◂ rat-dark ▸"),
            "Theme cycle must not truncate at {width} cols:\n{top_v}"
        );
        assert!(
            top_v.contains("○ browser") && top_v.contains("Allow"),
            "Notifications status and Allow button must wrap cleanly at {width} cols:\n{top_v}"
        );
        for line in &extract_popup_body(&top_v) {
            assert!(
                !line.contains('…'),
                "Top Settings row must not truncate at {width} cols: {line:?}\n{top_v}"
            );
        }
        // Pointer hits on wrapped Theme arrows and wrapped Notifications Allow button.
        let theme_idx = Setting::ALL
            .iter()
            .position(|&s| s == Setting::Theme)
            .unwrap();
        let notif_idx = Setting::ALL
            .iter()
            .position(|&s| s == Setting::Notifications)
            .unwrap();
        let has_theme_arrow = (0..width)
            .any(|x| (0..top_h).any(|y| app.hits.at(x, y) == Some(HitId::Setting(theme_idx, 1))));
        let has_allow_hit = (0..width)
            .any(|x| (0..top_h).any(|y| app.hits.at(x, y) == Some(HitId::Setting(notif_idx, 1))));
        assert!(
            has_theme_arrow && has_allow_hit,
            "wrapped Settings rows must keep interactive hit targets at {width} cols"
        );
    }
}

#[test]
fn editable_settings_stay_single_line_without_jumping_height() {
    use crate::lineedit::LineEdit;
    use crate::modal::{Modal, Setting, SettingsMenu};

    let popup_bounds = |rendered: &str| -> (usize, usize) {
        let mut top = None;
        let mut bottom = None;
        for (idx, line) in rendered.lines().enumerate() {
            if line.contains("╭ Settings ") {
                top = Some(idx);
            }
            if line.contains('╰') && line.contains("Esc close") {
                bottom = Some(idx);
            }
        }
        let top = top.expect("expected Settings top border");
        let bottom = bottom.expect("expected Settings bottom border");
        (top, bottom - top + 1)
    };

    let long_dir = "/home/user/very/long/downloads/directory/matrix-rat-files-archive";
    let long_cmd = "llm --model very-long-model-name --system-prompt summarise-chat";

    for (setting, value) in [
        (Setting::DownloadDir, long_dir),
        (Setting::SummaryCommand, long_cmd),
    ] {
        let label = setting.label();
        for width in [64u16, 62, 36] {
            let mut app = App::demo();
            let mut m = SettingsMenu::select_on(setting, false, app.platform);
            m.editing = Some(LineEdit::from(value));
            app.modal = Some(Modal::Settings(m));
            app.on_event(key(KeyCode::Enter));

            // Height 60 leaves headroom so any row wrapping would visibly grow and
            // re-centre the Settings popup.
            let menu = SettingsMenu::select_on(setting, false, app.platform);
            app.modal = Some(Modal::Settings(menu));
            let before = render(&mut app, width, 60);
            let bounds_before = popup_bounds(&before);
            let setting_lines: Vec<&str> = before
                .lines()
                .filter(|l| l.contains(&format!("› {label}")))
                .collect();
            assert_eq!(
                setting_lines.len(),
                1,
                "{label} must render on a single row at {width} cols:\n{before}"
            );
            assert!(
                setting_lines[0].contains('…'),
                "long {label} must truncate with ellipsis on one line at {width} cols:\n{before}"
            );
            // The line right after the selected editable row must not be a wrapped
            // continuation of its value.
            let row_idx = before
                .lines()
                .position(|l| l.contains(&format!("› {label}")))
                .unwrap();
            let next_line = before.lines().nth(row_idx + 1).unwrap_or("");
            assert!(
                !next_line.contains("archive") && !next_line.contains("summarise-chat"),
                "{label} must not wrap onto the following line at {width} cols:\n{before}"
            );

            // Enter edit mode via Enter and verify popup position and height stay identical.
            app.on_event(key(KeyCode::Enter));
            assert!(
                matches!(&app.modal, Some(Modal::Settings(m)) if m.editing.is_some()),
                "Enter must start editing {label}"
            );
            let during = render(&mut app, width, 60);
            let bounds_during = popup_bounds(&during);
            assert_eq!(
                bounds_during, bounds_before,
                "editing {label} at {width} cols must not change popup position or height:\nbefore:\n{before}\nduring:\n{during}"
            );
        }
    }
}
