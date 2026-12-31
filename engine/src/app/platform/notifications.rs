//! Notifications in the browser, which has to allow them first: what the settings say of that, when
//! it is asked, and that nothing is shown or kept before. Also when a room counts as seen to its
//! end, upon which its notifications go ([`App::open_room_at_main_bottom`]).

use super::{key, render, toast};
use crate::action::Action;
use crate::app::{App, OsRequest};
use crate::input::KeyCode;
use crate::matrix::Notice;
use crate::modal::{Modal, Setting};
use crate::notify::{NotificationPermission, NotifyMode};
use crate::palette::{Palette, Target};
use crate::platform::Platform;
use crate::ui::hit::HitId;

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
