use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::config::Config;
use crate::matrix::{MatrixEvent, MatrixHandle};
use crate::modal::{Modal, Setting};
use crate::model::{RoomCategory, RoomSummary};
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
    let (mut app, _storage, _commands) =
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
    // Off and nothing done while it is off: a subscription left from before goes.
    let tidy = os_push(&mut app);
    let [OsRequest::PushUnsubscribe { request }] = tidy.as_slice() else {
        panic!("{tidy:?}");
    };
    app.on_push_unsubscribed(*request, None);
    assert!(matches!(
        pushes(&mut commands).as_slice(),
        [PushCmd::Unregister { pushkey: None, .. }]
    ));
    app.on_matrix(MatrixEvent::Push(PushEvent::Unregistered {
        request: *request,
        result: Ok(()),
    }));
    assert_eq!(toast(&app), None, "a tidy-up says nothing");
    let shown = app.push_shown();
    assert_eq!((shown.value, shown.enabled, shown.on), ("off", true, false));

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
    if let Some(Modal::Settings(menu)) = &mut app.modal {
        menu.confirm_logout = true;
    }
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
    let shown = format!("{:?} {:?}", app.push, app.take_os_requests());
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
