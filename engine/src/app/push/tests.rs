use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::app::question::About;
use crate::config::Config;
use crate::matrix::{Hold, MatrixEvent, MatrixHandle, RoomCategory, RoomSummary};
use crate::modal::{Modal, Setting};
use crate::palette::{Palette, Target};
use crate::platform::Platform;
use crate::probes::NothingHere;
use crate::push::{KEY_LEN, WELL_KNOWN_KEY};
use crate::storage::MemStorage;
use crate::theme::ColorScheme;

const GATEWAY_URL: &str = "https://matrix.example.org/_matrix/push/v1/notify";

fn key_bytes() -> [u8; KEY_LEN] {
    let mut key = [3u8; KEY_LEN];
    key[0] = 0x04;
    key
}

fn offered() -> Offer {
    let body = serde_json::json!({
        WELL_KNOWN_KEY: {
            "url": GATEWAY_URL,
            "vapid_public_key": URL_SAFE_NO_PAD.encode(key_bytes()),
        }
    });
    Offer::read(body.to_string().as_bytes())
}

fn subscription(endpoint: &str) -> Subscription {
    let mut p256dh = [8u8; KEY_LEN];
    p256dh[0] = 0x04;
    Subscription::read(
        &serde_json::json!({
            "endpoint": endpoint,
            "keys": {
                "p256dh": URL_SAFE_NO_PAD.encode(p256dh),
                "auth": URL_SAFE_NO_PAD.encode([1u8; 16]),
            }
        })
        .to_string(),
    )
    .unwrap()
}

/// The browser app with a session's worker, its settings stored, before the login.
fn browser(config: &Config) -> (App, MemStorage, UnboundedReceiver<MatrixCmd>) {
    let storage = MemStorage::default();
    if config.push_when_closed {
        // As a start finds it: the setting stored on this device.
        crate::config::save_setting(&storage, "push_when_closed", true).unwrap();
    }
    let (handle, commands) = MatrixHandle::for_test();
    let mut app = App::new_in_scheme(
        config,
        Box::new(storage.clone()),
        Box::new(NothingHere),
        Some(handle),
        ColorScheme::Dark,
    );
    app.set_platform(Platform::Browser);
    app.set_config_stored(true);
    app.set_push_support(Support::Supported, "de-AT");
    (app, storage, commands)
}

fn log_in(app: &mut App) {
    app.on_matrix(MatrixEvent::LoggedIn {
        user_id: "@alice:example.org".into(),
    });
}

fn pushes(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<PushCmd> {
    let mut out = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if let MatrixCmd::Push(command) = command {
            out.push(command);
        }
    }
    out
}

/// The question to the server, as the login sent it.
fn discovered(commands: &mut UnboundedReceiver<MatrixCmd>) -> u64 {
    match pushes(commands).as_slice() {
        [PushCmd::Discover { request }] => *request,
        other => panic!("{other:?}"),
    }
}

fn os_push(app: &mut App) -> Vec<OsRequest> {
    app.take_os_requests()
        .into_iter()
        .filter(|request| {
            matches!(
                request,
                OsRequest::PushSubscribe { .. } | OsRequest::PushUnsubscribe { .. }
            )
        })
        .collect()
}

fn toast(app: &App) -> Option<&str> {
    app.toast.as_ref().map(|(text, _)| text.as_str())
}

fn stored(storage: &MemStorage) -> bool {
    Config::load_from(storage).unwrap().push_when_closed
}

/// A session whose server offers push, with notifications allowed or not yet asked.
fn offered_session(
    config: &Config,
    permission: NotificationPermission,
) -> (App, MemStorage, UnboundedReceiver<MatrixCmd>) {
    let (mut app, storage, mut commands) = browser(config);
    app.on_notification_permission(permission);
    log_in(&mut app);
    let request = discovered(&mut commands);
    app.on_matrix(MatrixEvent::Push(PushEvent::Offer {
        request,
        offer: offered(),
    }));
    (app, storage, commands)
}

#[test]
fn the_row_is_greyed_with_its_reason_until_the_server_offers_push() {
    let (mut app, _storage, mut commands) = browser(&Config::default());
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "not available");
    assert_eq!(app.push_shown().why, Some("Log in first."));

    log_in(&mut app);
    let request = discovered(&mut commands);
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "checking…");
    assert!(!app.push_shown().enabled);

    for (offer, why) in [
        (Offer::NotOffered, NOT_OFFERED),
        (Offer::Unusable, UNUSABLE),
    ] {
        app.push.asking = Some(request);
        app.on_matrix(MatrixEvent::Push(PushEvent::Offer { request, offer }));
        let shown = app.push_shown();
        assert_eq!(
            (shown.value, shown.why, shown.enabled),
            ("not offered", Some(why), false)
        );
        // Chosen all the same (a click, the palette): it says why and asks nothing.
        app.take_os_requests();
        app.change_setting(Setting::PushWhenClosed, 0);
        assert_eq!(toast(&app), Some(why));
        assert!(os_push(&mut app).is_empty());
        assert!(pushes(&mut commands).is_empty());
    }
    assert!(NOT_OFFERED.contains("offers no push for this app"));

    // A server that could not be asked is asked again when the row is chosen.
    app.push.asking = Some(request);
    app.on_matrix(MatrixEvent::Push(PushEvent::Offer {
        request,
        offer: Offer::Unreachable,
    }));
    let shown = app.push_shown();
    assert_eq!((shown.value, shown.enabled), ("off", true));
    assert_eq!(shown.why, Some(UNREACHABLE));
    app.change_setting(Setting::PushWhenClosed, 0);
    assert_eq!(toast(&app), Some("Asking your server again…"));
    assert!(matches!(
        pushes(&mut commands).as_slice(),
        [PushCmd::Discover { request: again }] if *again != request
    ));
}

#[test]
fn switched_on_it_stays_on_while_the_server_cannot_be_asked_and_can_be_switched_off() {
    let config = Config::parse("push_when_closed = true").unwrap();
    let (mut app, storage, mut commands) = browser(&config);
    app.on_notification_permission(NotificationPermission::Granted);
    log_in(&mut app);
    let request = discovered(&mut commands);
    app.on_matrix(MatrixEvent::Push(PushEvent::Offer {
        request,
        offer: Offer::Unreachable,
    }));
    // Nothing is changed: the pusher of before may well work.
    assert!(os_push(&mut app).is_empty());
    assert!(stored(&storage));
    let shown = app.push_shown();
    assert_eq!(
        (shown.value, shown.why, shown.enabled),
        ("on", Some(UNREACHABLE_ON), true)
    );
    app.change_setting(Setting::PushWhenClosed, 0);
    assert!(!stored(&storage));
    assert!(matches!(
        os_push(&mut app).as_slice(),
        [OsRequest::PushUnsubscribe { .. }]
    ));
}

#[test]
fn a_browser_or_a_page_without_push_says_why_and_the_terminal_has_no_such_row() {
    let (mut app, _storage, mut commands) = browser(&Config::default());
    app.set_push_support(Support::IosNotInstalled, "en");
    log_in(&mut app);
    // Not asked at all: nothing would come of it.
    assert!(pushes(&mut commands).is_empty());
    let shown = app.push_shown();
    assert_eq!((shown.value, shown.enabled), ("not available", false));
    assert!(shown.why.unwrap().contains("Home Screen"));
    assert!(shown.why.unwrap().contains("16.4"));
    app.set_push_support(Support::IosTooOld, "en");
    assert!(app.push_shown().why.unwrap().contains("16.4"));

    // Notifications blocked in the browser.
    let (app, _storage, _commands) =
        offered_session(&Config::default(), NotificationPermission::Denied);
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "blocked");
    assert!(!app.push_shown().enabled);

    // The demo has no account.
    let mut demo = App::demo();
    demo.set_platform(Platform::Browser);
    demo.set_push_support(Support::Supported, "en");
    assert_eq!(demo.setting_value(Setting::PushWhenClosed), "not available");

    // The terminal: neither the row nor a way to change it.
    assert!(!Setting::PushWhenClosed.available_on(Platform::Terminal));
    let mut terminal = App::demo();
    terminal.change_setting(Setting::PushWhenClosed, 0);
    assert!(!terminal.push.wanted);
    assert!(os_push(&mut terminal).is_empty());
}

#[test]
fn switching_on_subscribes_with_the_servers_key_and_sets_the_pusher() {
    let (mut app, storage, mut commands) =
        offered_session(&Config::default(), NotificationPermission::Default);
    // Off and nothing done while it is off: a subscription left from before goes,
    // quietly, and the row does not wait for it.
    let tidy = os_push(&mut app);
    let [OsRequest::PushUnsubscribe { request }] = tidy.as_slice() else {
        panic!("{tidy:?}");
    };
    let shown = app.push_shown();
    assert_eq!((shown.value, shown.enabled, shown.on), ("off", true, false));
    // The browser had none: there is no pusher to remove.
    app.on_push_unsubscribed(*request, None);
    assert!(pushes(&mut commands).is_empty());
    assert_eq!(toast(&app), None, "a tidy-up says nothing");

    // A tap: the browser is asked (it asks for notifications itself, in the tap).
    app.perform(crate::action::Action::Setting(Setting::PushWhenClosed));
    let asked = os_push(&mut app);
    let [OsRequest::PushSubscribe { request, key }] = asked.as_slice() else {
        panic!("{asked:?}");
    };
    assert_eq!(key, &key_bytes());
    assert!(stored(&storage));
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "turning on…");

    let browser = subscription("https://fcm.googleapis.com/fcm/send/abc");
    app.on_push_subscribed(*request, Ok(browser.clone()));
    let sent = pushes(&mut commands);
    let [
        PushCmd::Register {
            request: registered,
            gateway,
            subscription,
            lang,
        },
    ] = sent.as_slice()
    else {
        panic!("{sent:?}");
    };
    assert_eq!(registered, request);
    assert_eq!(gateway.url(), GATEWAY_URL);
    assert_eq!(subscription, &browser);
    assert_eq!(lang, "de-AT");
    app.on_matrix(MatrixEvent::Push(PushEvent::Registered {
        request: *request,
        result: Ok(()),
    }));
    let shown = app.push_shown();
    assert_eq!((shown.value, shown.on), ("on", true));
    assert!(toast(&app).unwrap().contains("never the text"));

    // Off again: the subscription goes, then the pusher with its key.
    app.change_setting(Setting::PushWhenClosed, 0);
    assert!(!stored(&storage));
    let asked = os_push(&mut app);
    let [OsRequest::PushUnsubscribe { request }] = asked.as_slice() else {
        panic!("{asked:?}");
    };
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "turning off…");
    app.on_push_unsubscribed(*request, Some(browser.clone()));
    let sent = pushes(&mut commands);
    assert!(
        matches!(sent.as_slice(), [PushCmd::Unregister { request: r, pushkey: Some(key) }]
            if r == request && key == browser.pushkey()),
        "{sent:?}"
    );
    app.on_matrix(MatrixEvent::Push(PushEvent::Unregistered {
        request: *request,
        result: Ok(()),
    }));
    assert_eq!(toast(&app), Some("Notifications when closed: off"));
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "off");
}

#[test]
fn a_refusal_switches_the_setting_off_again_and_says_why() {
    let (mut app, storage, mut commands) =
        offered_session(&Config::default(), NotificationPermission::Default);
    app.take_os_requests();
    app.change_setting(Setting::PushWhenClosed, 1);
    let [OsRequest::PushSubscribe { request, .. }] = os_push(&mut app)[..] else {
        panic!("not asked");
    };
    app.on_push_subscribed(request, Err(SubscribeFailure::NotAllowed));
    assert_eq!(toast(&app), Some(SubscribeFailure::NotAllowed.text()));
    assert!(!stored(&storage));
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "off");
    assert!(pushes(&mut commands).is_empty());

    // The server refuses the pusher: the subscription is dropped again.
    app.change_setting(Setting::PushWhenClosed, 1);
    let [OsRequest::PushSubscribe { request, .. }] = os_push(&mut app)[..] else {
        panic!("not asked");
    };
    app.on_push_subscribed(request, Ok(subscription("https://fcm.googleapis.com/x")));
    pushes(&mut commands);
    app.on_matrix(MatrixEvent::Push(PushEvent::Registered {
        request,
        result: Err("Your server did not take this device for notifications (HTTP 400)".into()),
    }));
    assert_eq!(
        toast(&app),
        Some("Your server did not take this device for notifications (HTTP 400)")
    );
    assert!(!stored(&storage));
    assert!(matches!(
        os_push(&mut app).as_slice(),
        [OsRequest::PushUnsubscribe { .. }]
    ));
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "off");
}

/// At the start, with the setting off, a subscription left from before is dropped: a
/// tap meanwhile switches on as usual, and the dropped one's pusher still goes.
#[test]
fn a_tap_while_an_old_subscription_is_dropped_switches_on() {
    let (mut app, _storage, mut commands) =
        offered_session(&Config::default(), NotificationPermission::Granted);
    let [OsRequest::PushUnsubscribe { request: tidy }] = os_push(&mut app)[..] else {
        panic!("no tidy-up");
    };
    app.change_setting(Setting::PushWhenClosed, 0);
    let [OsRequest::PushSubscribe { request, .. }] = os_push(&mut app)[..] else {
        panic!("not asked");
    };
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "turning on…");

    // The shell drops the old one first (it does the browser's work in order).
    let old = subscription("https://fcm.googleapis.com/old");
    app.on_push_unsubscribed(tidy, Some(old.clone()));
    let sent = pushes(&mut commands);
    assert!(
        matches!(sent.as_slice(), [PushCmd::Unregister { request: r, pushkey: Some(key) }]
            if *r == tidy && key == old.pushkey()),
        "{sent:?}"
    );
    app.on_matrix(MatrixEvent::Push(PushEvent::Unregistered {
        request: tidy,
        result: Err("Your server did not answer".into()),
    }));
    assert_eq!(toast(&app), None, "a tidy-up says nothing");
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "turning on…");

    app.on_push_subscribed(request, Ok(subscription("https://fcm.googleapis.com/new")));
    assert!(matches!(
        pushes(&mut commands).as_slice(),
        [PushCmd::Register { .. }]
    ));
    app.on_matrix(MatrixEvent::Push(PushEvent::Registered {
        request,
        result: Ok(()),
    }));
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "on");
}

#[test]
fn with_the_setting_on_each_start_subscribes_and_registers_again_without_a_tap() {
    let config = Config::parse("push_when_closed = true").unwrap();
    let (mut app, storage, mut commands) =
        offered_session(&config, NotificationPermission::Granted);
    let asked = os_push(&mut app);
    let [OsRequest::PushSubscribe { request, key }] = asked.as_slice() else {
        panic!("{asked:?}");
    };
    assert_eq!(key, &key_bytes());
    app.on_push_subscribed(*request, Ok(subscription("https://fcm.googleapis.com/y")));
    assert!(matches!(
        pushes(&mut commands).as_slice(),
        [PushCmd::Register { .. }]
    ));
    // The server does not take it this time: still on, and the row says so.
    app.on_matrix(MatrixEvent::Push(PushEvent::Registered {
        request: *request,
        result: Err("Your server did not answer; try again later".into()),
    }));
    assert_eq!(toast(&app), None);
    assert!(stored(&storage));
    let shown = app.push_shown();
    assert_eq!(
        (shown.value, shown.why, shown.enabled),
        ("not working", Some(NOT_REGISTERED), true)
    );
    // Enter tries again.
    app.change_setting(Setting::PushWhenClosed, 0);
    assert!(matches!(
        os_push(&mut app).as_slice(),
        [OsRequest::PushSubscribe { .. }]
    ));

    // The site's permission was taken back since: off, and the subscription goes.
    let (mut app, storage, _commands) = offered_session(&config, NotificationPermission::Default);
    assert!(!stored(&storage));
    assert!(matches!(
        os_push(&mut app).as_slice(),
        [OsRequest::PushUnsubscribe { .. }]
    ));
}

/// Notifications taken back in the browser while the app runs (the shell reads them
/// again at each focus): push could show nothing, so it is off at once, and the
/// subscription and its pusher go.
#[test]
fn notifications_taken_back_while_the_app_runs_switch_push_off_at_once() {
    let config = Config::parse("push_when_closed = true").unwrap();
    for (permission, value) in [
        (NotificationPermission::Denied, "blocked"),
        (NotificationPermission::Default, "off"),
    ] {
        let (mut app, storage, mut commands) =
            offered_session(&config, NotificationPermission::Granted);
        let [OsRequest::PushSubscribe { request, .. }] = os_push(&mut app)[..] else {
            panic!("not asked");
        };
        let browser = subscription("https://fcm.googleapis.com/w");
        app.on_push_subscribed(request, Ok(browser.clone()));
        pushes(&mut commands);
        app.on_matrix(MatrixEvent::Push(PushEvent::Registered {
            request,
            result: Ok(()),
        }));
        assert_eq!(app.setting_value(Setting::PushWhenClosed), "on");

        app.on_notification_permission(permission);
        assert!(!stored(&storage));
        let shown = app.push_shown();
        assert_eq!((shown.value, shown.on), (value, false));
        let [OsRequest::PushUnsubscribe { request }] = os_push(&mut app)[..] else {
            panic!("the subscription stays");
        };
        app.on_push_unsubscribed(request, Some(browser.clone()));
        let sent = pushes(&mut commands);
        assert!(
            matches!(sent.as_slice(), [PushCmd::Unregister { pushkey: Some(key), .. }]
                if key == browser.pushkey()),
            "{sent:?}"
        );
        assert_eq!(toast(&app), None);
    }

    // While the start subscribes again: that goes too, and its answer is dropped.
    let (mut app, storage, mut commands) =
        offered_session(&config, NotificationPermission::Granted);
    let [OsRequest::PushSubscribe { request, .. }] = os_push(&mut app)[..] else {
        panic!("not asked");
    };
    app.on_notification_permission(NotificationPermission::Denied);
    assert!(!stored(&storage));
    assert!(matches!(
        os_push(&mut app).as_slice(),
        [OsRequest::PushUnsubscribe { .. }]
    ));
    app.on_push_subscribed(request, Ok(subscription("https://fcm.googleapis.com/v")));
    assert!(pushes(&mut commands).is_empty());

    // The user's own switching on, waiting for the browser: its answer says how it went.
    let (mut app, storage, _commands) =
        offered_session(&Config::default(), NotificationPermission::Granted);
    app.take_os_requests();
    app.change_setting(Setting::PushWhenClosed, 1);
    let [OsRequest::PushSubscribe { request, .. }] = os_push(&mut app)[..] else {
        panic!("not asked");
    };
    app.on_notification_permission(NotificationPermission::Denied);
    assert!(os_push(&mut app).is_empty());
    app.on_push_subscribed(request, Err(SubscribeFailure::NotAllowed));
    assert_eq!(toast(&app), Some(SubscribeFailure::NotAllowed.text()));
    assert!(!stored(&storage));

    // Allowed for the first time (at the start, or in a tap): nothing is switched off.
    let (mut app, storage, _commands) = browser(&config);
    app.on_notification_permission(NotificationPermission::Granted);
    assert!(stored(&storage));
    assert!(os_push(&mut app).is_empty());
}

/// A server that could not be asked: the doctor says so, the setting on or off, and
/// the dot is the row's.
#[test]
fn the_doctor_says_when_the_server_could_not_be_asked() {
    for wanted in [true, false] {
        let config = Config::parse(&format!("push_when_closed = {wanted}")).unwrap();
        let (mut app, _storage, mut commands) = browser(&config);
        app.on_notification_permission(NotificationPermission::Granted);
        log_in(&mut app);
        let request = discovered(&mut commands);
        app.on_matrix(MatrixEvent::Push(PushEvent::Offer {
            request,
            offer: Offer::Unreachable,
        }));
        let doctor = app.push_doctor().unwrap();
        assert_eq!(doctor.value, if wanted { "on" } else { "off" });
        let hint = doctor.hint.unwrap();
        assert!(hint.contains("could not be asked"), "{hint}");
        assert!(!hint.contains("off until switched on"), "{hint}");
        assert_eq!(app.push_shown().on, wanted);
    }
}

#[test]
fn a_changed_subscription_is_registered_again() {
    let config = Config::parse("push_when_closed = true").unwrap();
    let (mut app, _storage, mut commands) =
        offered_session(&config, NotificationPermission::Granted);
    let [OsRequest::PushSubscribe { request, .. }] = os_push(&mut app)[..] else {
        panic!("not asked");
    };
    app.on_push_subscribed(request, Ok(subscription("https://fcm.googleapis.com/1")));
    pushes(&mut commands);
    app.on_matrix(MatrixEvent::Push(PushEvent::Registered {
        request,
        result: Ok(()),
    }));
    app.on_push_changed();
    let [OsRequest::PushSubscribe { request: again, .. }] = os_push(&mut app)[..] else {
        panic!("not asked again");
    };
    assert_ne!(again, request);
    app.on_push_subscribed(again, Ok(subscription("https://fcm.googleapis.com/2")));
    assert!(matches!(
        pushes(&mut commands).as_slice(),
        [PushCmd::Register { subscription, .. }]
            if subscription == &self::subscription("https://fcm.googleapis.com/2")
    ));
}

#[test]
fn answers_for_another_request_or_an_ended_session_are_dropped() {
    let (mut app, storage, mut commands) =
        offered_session(&Config::default(), NotificationPermission::Granted);
    app.take_os_requests();
    app.change_setting(Setting::PushWhenClosed, 1);
    let [OsRequest::PushSubscribe { request, .. }] = os_push(&mut app)[..] else {
        panic!("not asked");
    };
    app.on_push_subscribed(
        request + 7,
        Ok(subscription("https://fcm.googleapis.com/z")),
    );
    app.on_matrix(MatrixEvent::Push(PushEvent::Registered {
        request: request + 7,
        result: Ok(()),
    }));
    app.on_matrix(MatrixEvent::Push(PushEvent::Offer {
        request: request + 7,
        offer: Offer::NotOffered,
    }));
    assert!(pushes(&mut commands).is_empty());
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "turning on…");
    assert!(stored(&storage));
}

/// What a server offered and what was asked of it goes with the session; the setting stays.
#[test]
fn nothing_of_the_ended_sessions_push_is_left() {
    let config = Config::parse("push_when_closed = true").unwrap();
    let (mut app, _storage, _commands) = offered_session(&config, NotificationPermission::Granted);
    app.push = PushState {
        offer: Some(offered()),
        asking: Some(1),
        busy: Some(Busy::Off { request: 2 }),
        tidying: Some(3),
        active: true,
        trouble: Some("it did not work"),
        ..std::mem::take(&mut app.push)
    };
    // (A login that is needed switches the setting off, too.)
    app.on_matrix(MatrixEvent::Blocked {
        hold: Hold::Keyring,
        reason: "the keyring is locked".into(),
    });
    let push = &app.push;
    let left = [
        ("offer", push.offer.is_some()),
        ("asking", push.asking.is_some()),
        ("busy", push.busy.is_some()),
        ("tidying", push.tidying.is_some()),
        ("active", push.active),
        ("trouble", push.trouble.is_some()),
    ];
    let left: Vec<&str> = left.iter().filter(|it| it.1).map(|it| it.0).collect();
    assert!(left.is_empty(), "left: {left:?}");
    assert!(push.wanted);
}

#[test]
fn logging_out_drops_the_subscription_and_switches_the_setting_off() {
    let config = Config::parse("push_when_closed = true").unwrap();
    let (mut app, storage, mut commands) =
        offered_session(&config, NotificationPermission::Granted);
    let [OsRequest::PushSubscribe { request, .. }] = os_push(&mut app)[..] else {
        panic!("not asked");
    };
    app.on_push_subscribed(request, Ok(subscription("https://fcm.googleapis.com/q")));
    pushes(&mut commands);
    app.on_matrix(MatrixEvent::Push(PushEvent::Registered {
        request,
        result: Ok(()),
    }));

    // Log out, confirmed: the worker is told (it removes the pusher before it logs
    // out), the browser drops the subscription, and the setting is off.
    app.perform(crate::action::Action::OpenSettings);
    app.set_window_asks(Some(About::Logout));
    app.change_setting(Setting::Logout, 0);
    let mut logout = false;
    while let Ok(command) = commands.try_recv() {
        logout |= matches!(command, MatrixCmd::Logout);
    }
    assert!(logout);
    assert!(!stored(&storage));
    let asked = os_push(&mut app);
    let Some(OsRequest::PushUnsubscribe { request }) = asked.first() else {
        panic!("{asked:?}");
    };
    // No session to tell any more: the pusher is the worker's to remove.
    app.on_push_unsubscribed(*request, Some(subscription("https://fcm.googleapis.com/q")));
    assert!(pushes(&mut commands).is_empty());

    // A session that ended for good (a new login is a new device) does the same.
    let (mut app, storage, _commands) = offered_session(&config, NotificationPermission::Granted);
    app.take_os_requests();
    app.on_matrix(MatrixEvent::NeedLogin { reason: None });
    assert!(!stored(&storage));
    assert!(matches!(
        os_push(&mut app).as_slice(),
        [OsRequest::PushUnsubscribe { .. }]
    ));
    assert_eq!(app.setting_value(Setting::PushWhenClosed), "not available");
}

/// The browser may not have had its turn since the login: nobody is subscribed for a session
/// that has ended meanwhile.
#[test]
fn a_session_that_ends_leaves_no_subscription_to_make() {
    let config = Config::parse("push_when_closed = true").unwrap();
    let ends = [
        MatrixEvent::NeedLogin { reason: None },
        MatrixEvent::Blocked {
            hold: Hold::Keyring,
            reason: "the keyring is locked".into(),
        },
    ];
    for end in ends {
        let (mut app, _storage, _commands) =
            offered_session(&config, NotificationPermission::Granted);
        app.on_matrix(end);
        let left = os_push(&mut app);
        assert!(
            !left
                .iter()
                .any(|it| matches!(it, OsRequest::PushSubscribe { .. })),
            "{left:?}"
        );
    }
}

#[test]
fn a_start_that_could_not_open_the_session_keeps_push_on() {
    // A locked keyring (or a store that cannot be read just now) is not the session's
    // end: its device and its subscription stay, and so does the setting.
    let config = Config::parse("push_when_closed = true").unwrap();
    let (mut app, storage, _commands) = offered_session(&config, NotificationPermission::Granted);
    app.take_os_requests();
    app.on_matrix(MatrixEvent::Blocked {
        hold: crate::matrix::Hold::Keyring,
        reason: "System keyring is locked.".into(),
    });
    assert!(stored(&storage));
    assert!(
        !os_push(&mut app)
            .iter()
            .any(|asked| matches!(asked, OsRequest::PushUnsubscribe { .. }))
    );
}

#[test]
fn the_palette_offers_the_row_greyed_with_the_reason_or_with_its_value() {
    let (app, _storage, _commands) = {
        let (mut app, storage, mut commands) = browser(&Config::default());
        log_in(&mut app);
        let request = discovered(&mut commands);
        app.on_matrix(MatrixEvent::Push(PushEvent::Offer {
            request,
            offer: Offer::NotOffered,
        }));
        (app, storage, commands)
    };
    let target = Target::Action(crate::action::Action::Setting(Setting::PushWhenClosed));
    let palette = Palette::open(app.palette_context());
    let entry = palette.entries.iter().find(|e| e.target == target).unwrap();
    assert!(!entry.enabled);
    assert_eq!(
        entry.hint.as_deref(),
        Some("your server offers no push for this app")
    );

    let (app, _storage, _commands) =
        offered_session(&Config::default(), NotificationPermission::Granted);
    let palette = Palette::open(app.palette_context());
    let entry = palette.entries.iter().find(|e| e.target == target).unwrap();
    assert!(entry.enabled);
    assert_eq!(entry.hint.as_deref(), Some("off"));
}

#[test]
fn the_push_state_and_its_requests_print_no_key_or_address() {
    let (mut app, _storage, _commands) =
        offered_session(&Config::default(), NotificationPermission::Granted);
    app.take_os_requests();
    app.change_setting(Setting::PushWhenClosed, 1);
    let requests = app.take_os_requests();
    let shown = format!("{:?} {requests:?}", app.push);
    for private in ["example", "matrix.", "de-AT", "[4, 3, 3"] {
        assert!(!shown.contains(private), "{private} in {shown}");
    }
    assert!(shown.contains("PushSubscribe"), "{shown}");
}

fn room(id: &str, name: &str) -> RoomSummary {
    RoomSummary {
        encrypted: false,
        id: id.into(),
        name: name.into(),
        category: RoomCategory::Room,
        notifications: 0,
        server_notifications: 0,
        mention: false,
        mentions: 0,
        unread: false,
        marked_unread: false,
        preview: None,
        avatar: None,
        alias: None,
        direct: false,
        muted: false,
        call_participants: 0,
        lineage: Default::default(),
    }
}

/// A tap on a push notification opens the app with the room's opaque tag in its
/// address; the shell turns it into a test, and the room it names opens once the rooms
/// are there.
#[test]
fn a_room_named_by_a_notifications_tag_opens_once_the_rooms_are_there() {
    let (mut app, _storage, _commands) = browser(&Config::default());
    app.set_startup_room(Box::new(|room_id| room_id == "!second:example.org"));
    log_in(&mut app);
    app.on_matrix(MatrixEvent::Rooms(vec![
        room("!first:example.org", "First"),
        room("!second:example.org", "Second"),
    ]));
    app.maybe_open_startup_target();
    assert_eq!(app.open_room_id(), Some("!second:example.org"));
    assert!(app.startup_room.is_none());

    // A room that is not there once the sync is done: said, and given up.
    app.set_startup_room(Box::new(|room_id| room_id == "!gone:example.org"));
    app.maybe_open_startup_target();
    assert!(app.startup_room.is_some(), "waits for the sync");
    app.on_matrix(MatrixEvent::Sync(crate::matrix::SyncStatus::Synced));
    app.maybe_open_startup_target();
    assert!(app.startup_room.is_none());
    assert_eq!(
        toast(&app),
        Some("The room of that notification is not in your list")
    );
    assert_eq!(app.open_room_id(), Some("!second:example.org"));
}

/// Every reason the row gives, and its own hint, is shown whole under the settings, at
/// 80x24.
#[test]
fn every_reason_fits_the_settings_hint_at_80_by_24() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut cases: Vec<App> = Vec::new();
    for support in [
        Support::Missing,
        Support::IosNotInstalled,
        Support::IosTooOld,
    ] {
        let (mut app, _storage, _commands) = browser(&Config::default());
        app.set_push_support(support, "en");
        log_in(&mut app);
        cases.push(app);
    }
    for (permission, offer, wanted, trouble, busy) in [
        (
            NotificationPermission::Denied,
            Some(offered()),
            false,
            None,
            None,
        ),
        (
            NotificationPermission::Unavailable,
            Some(offered()),
            false,
            None,
            None,
        ),
        (NotificationPermission::Granted, None, false, None, None),
        (
            NotificationPermission::Granted,
            Some(Offer::NotOffered),
            false,
            None,
            None,
        ),
        (
            NotificationPermission::Granted,
            Some(Offer::Unusable),
            false,
            None,
            None,
        ),
        (
            NotificationPermission::Granted,
            Some(Offer::Unreachable),
            false,
            None,
            None,
        ),
        (
            NotificationPermission::Granted,
            Some(Offer::Unreachable),
            true,
            None,
            None,
        ),
        (
            NotificationPermission::Granted,
            Some(offered()),
            true,
            Some(NOT_REGISTERED),
            None,
        ),
        (
            NotificationPermission::Granted,
            Some(offered()),
            true,
            Some(NOT_SUBSCRIBED),
            None,
        ),
        (
            NotificationPermission::Granted,
            Some(offered()),
            false,
            None,
            None,
        ),
        (
            NotificationPermission::Granted,
            Some(offered()),
            true,
            None,
            Some(Busy::On {
                request: 1,
                by_user: true,
            }),
        ),
    ] {
        let (mut app, _storage, _commands) = browser(&Config::default());
        app.on_notification_permission(permission);
        log_in(&mut app);
        app.push.offer = offer;
        app.push.wanted = wanted;
        app.push.trouble = trouble;
        app.push.busy = busy;
        cases.push(app);
    }
    let (mut logged_out, _storage, _commands) = browser(&Config::default());
    logged_out.push.offer = Some(offered());
    cases.push(logged_out);

    for mut app in cases {
        let shown = app.push_shown();
        let why = shown
            .why
            .unwrap_or_else(|| Setting::PushWhenClosed.hint_for(Platform::Browser));
        app.modal = Some(Modal::Settings(crate::modal::SettingsMenu::select_on(
            Setting::PushWhenClosed,
            false,
            Platform::Browser,
        )));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..24)
            .map(|y| {
                (0..80)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .replace(['│', '╭', '╮', '╰', '╯', '─'], " ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|row| !row.is_empty())
            .collect();
        // The hint wraps inside the popup, and the panes beside it share its rows: its
        // words, in order.
        let screen = rows.join(" ");
        let mut rest = screen.as_str();
        for word in why.split_whitespace() {
            let Some(at) = rest.find(word) else {
                panic!("{word:?} of {why:?} missing:\n{}", rows.join("\n"));
            };
            rest = &rest[at + word.len()..];
        }
        // The label is longer than the column: its value goes under it.
        let label = rows
            .iter()
            .position(|row| row.contains("Notifications when closed"))
            .unwrap();
        let state = |row: &str| {
            row.contains(&format!("○ {}", shown.value))
                || row.contains(&format!("● {}", shown.value))
        };
        assert!(
            !state(&rows[label]) && state(&rows[label + 1]),
            "{}",
            rows.join("\n")
        );
    }
}
