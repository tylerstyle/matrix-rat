//! Notifications while the app is closed (Web Push) in the page: what the browser can
//! do, its subscription with its push service (`OsRequest::PushSubscribe`,
//! `OsRequest::PushUnsubscribe`), and the tag key the service worker needs to tag a
//! push's notification as the page tags its own (`sw.js`, `push`). The rules are in
//! [`crate::push`]; the pusher is the engine's worker's (`MatrixCmd::Push`).
//!
//! Nothing here is logged but kinds: never an endpoint, a key or a secret.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;

use js_sys::{Array, Function, JSON, Object, Promise, Reflect, Uint8Array};
use matrix_rat_engine::engine::{
    NotificationPermission, PushSubscribeFailure, PushSubscription, PushSupport,
};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::ServiceWorkerRegistration;

use crate::push::{self, Browser};
use crate::shell::{Shell, Work, run_from};
use crate::{dom, notify, notify_dom, service_worker};

/// How long a subscription waits for the service worker (on a first visit it may still
/// be installing).
const WORKER_WAIT: Duration = Duration::from_secs(20);

thread_local! {
    /// The last of the browser's subscribing and unsubscribing, begun: each waits for
    /// the one before. A quiet unsubscribe at the start and a tap's subscribe right after
    /// it would otherwise cross (the subscribe keeping the subscription the unsubscribe
    /// then drops).
    static LAST: RefCell<Option<Promise>> = const { RefCell::new(None) };
}

/// Runs `work` once the browser's push work begun before it has ended.
fn in_turn(work: impl Future<Output = ()> + 'static) {
    let before = LAST.with_borrow_mut(Option::take);
    let promise = wasm_bindgen_futures::future_to_promise(async move {
        if let Some(before) = before {
            // Each one's own failures are answered inside it: this one only waits.
            let _ = JsFuture::from(before).await;
        }
        work.await;
        Ok(JsValue::UNDEFINED)
    });
    LAST.with_borrow_mut(|last| *last = Some(promise));
}

/// What this browser can do, asked of nobody.
pub(crate) fn support() -> PushSupport {
    let Some(window) = dom::window() else {
        return PushSupport::Missing;
    };
    let navigator = window.navigator();
    let user_agent = navigator.user_agent().unwrap_or_default();
    let has = |target: &JsValue, name: &str| {
        Reflect::get(target, &JsValue::from_str(name))
            .is_ok_and(|value| !value.is_undefined() && !value.is_null())
    };
    let standalone = window
        .match_media("(display-mode: standalone)")
        .ok()
        .flatten()
        .is_some_and(|query| query.matches())
        || Reflect::get(&navigator, &JsValue::from_str("standalone"))
            .ok()
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
    let push_api = window.is_secure_context()
        && service_worker::supported()
        && has(&window, "PushManager")
        && has(&window, "Notification");
    push::support(&Browser {
        user_agent: &user_agent,
        touch_points: u32::try_from(navigator.max_touch_points()).unwrap_or(0),
        standalone,
        push_api,
    })
}

/// The browser's language, for the pusher (the engine checks its shape).
pub(crate) fn language() -> String {
    dom::window()
        .and_then(|window| window.navigator().language())
        .unwrap_or_default()
}

fn get(target: &JsValue, name: &str) -> Option<JsValue> {
    Reflect::get(target, &JsValue::from_str(name))
        .ok()
        .filter(|value| !value.is_undefined() && !value.is_null())
}

/// `target.name(...args)`, awaited: the promise's value, or what it was rejected with.
async fn call(target: &JsValue, name: &str, args: &Array) -> Result<JsValue, JsValue> {
    let function = get(target, name)
        .and_then(|function| function.dyn_into::<Function>().ok())
        .ok_or(JsValue::NULL)?;
    let result = function.apply(target, args)?;
    JsFuture::from(Promise::resolve(&result)).await
}

/// `OsRequest::PushSubscribe`: notifications are asked for first where they are not
/// allowed yet (inside the user's gesture: this runs in the key's or the tap's handler),
/// then the browser subscribes with the gateway's key, and the app hears how it went.
pub(crate) fn subscribe(shell: &Rc<Shell>, request: u64, key: [u8; 65]) {
    let weak = Rc::downgrade(shell);
    match dom::notification_permission() {
        NotificationPermission::Granted => in_turn(subscribe_now(weak, request, key)),
        NotificationPermission::Default => {
            dom::ask_notifications(move |permission| {
                run_from(&weak, Work::NotificationPermission(permission));
                if permission == NotificationPermission::Granted {
                    in_turn(subscribe_now(weak, request, key));
                } else {
                    let result = Err(PushSubscribeFailure::NotAllowed);
                    run_from(&weak, Work::PushSubscribed { request, result });
                }
            });
        }
        NotificationPermission::Denied | NotificationPermission::Unavailable => {
            let result = Err(PushSubscribeFailure::NotAllowed);
            run_from(&weak, Work::PushSubscribed { request, result });
        }
    }
}

async fn subscribe_now(shell: Weak<Shell>, request: u64, key: [u8; 65]) {
    let result = match service_worker::wait_ready(WORKER_WAIT).await {
        None => Err(PushSubscribeFailure::NoWorker),
        Some(registration) => {
            let result = subscribed(&registration, &key).await;
            if result.is_ok() {
                // The worker tags a push's notification as the page tags its own, so
                // that each replaces the other and a room's are closed when it is read.
                tell_worker(&registration, true);
            }
            result
        }
    };
    if let Err(failure) = &result {
        dom::log_kind(match failure {
            PushSubscribeFailure::NotAllowed => "push: notifications are not allowed",
            PushSubscribeFailure::NoWorker => "push: no service worker to subscribe with",
            PushSubscribeFailure::Refused => "push: the browser did not subscribe",
            PushSubscribeFailure::Unreadable => "push: the subscription could not be read",
        });
    }
    run_from(&shell, Work::PushSubscribed { request, result });
}

/// The subscription made with `key`: the one there is, if it was made with it, else a
/// new one (one made with another gateway's key goes first).
async fn subscribed(
    registration: &ServiceWorkerRegistration,
    key: &[u8; 65],
) -> Result<PushSubscription, PushSubscribeFailure> {
    let manager = get(registration, "pushManager").ok_or(PushSubscribeFailure::Refused)?;
    let existing = call(&manager, "getSubscription", &Array::new())
        .await
        .ok()
        .filter(|subscription| !subscription.is_null() && !subscription.is_undefined());
    if let Some(existing) = existing {
        if made_with(&existing, key)
            && let Some(subscription) = read(&existing)
        {
            return Ok(subscription);
        }
        if call(&existing, "unsubscribe", &Array::new()).await.is_err() {
            dom::log_kind("push: an older subscription could not be dropped");
        }
    }
    let options = Object::new();
    let _ = Reflect::set(
        &options,
        &JsValue::from_str("userVisibleOnly"),
        &JsValue::TRUE,
    );
    let _ = Reflect::set(
        &options,
        &JsValue::from_str("applicationServerKey"),
        &Uint8Array::from(&key[..]),
    );
    let subscription = call(&manager, "subscribe", &Array::of1(&options))
        .await
        .map_err(|error| {
            if get(&error, "name")
                .and_then(|name| name.as_string())
                .as_deref()
                == Some("NotAllowedError")
            {
                PushSubscribeFailure::NotAllowed
            } else {
                PushSubscribeFailure::Refused
            }
        })?;
    read(&subscription).ok_or(PushSubscribeFailure::Unreadable)
}

/// Whether `subscription` was made with the gateway's `key`
/// (`options.applicationServerKey`, where the browser tells it).
fn made_with(subscription: &JsValue, key: &[u8; 65]) -> bool {
    get(subscription, "options")
        .and_then(|options| get(&options, "applicationServerKey"))
        .filter(|given| given.is_instance_of::<js_sys::ArrayBuffer>())
        .is_some_and(|given| Uint8Array::new(&given).to_vec() == key)
}

/// The subscription as `toJSON()` gives it, read and checked by the engine.
fn read(subscription: &JsValue) -> Option<PushSubscription> {
    let to_json = get(subscription, "toJSON")?.dyn_into::<Function>().ok()?;
    let json = to_json.call0(subscription).ok()?;
    PushSubscription::read(&JSON::stringify(&json).ok()?.as_string()?)
}

/// Gives the service worker the page's tag key (`keep`), or has it forget it.
fn tell_worker(registration: &ServiceWorkerRegistration, keep: bool) {
    let Some(active) = registration.active() else {
        return;
    };
    let key = if keep {
        notify_dom::get_or_create_notice_key().map(|key| notify::encode_notice_key(&key))
    } else {
        None
    };
    let message = Object::new();
    let _ = Reflect::set(
        &message,
        &JsValue::from_str("type"),
        &JsValue::from_str(push::KEY_MESSAGE_TYPE),
    );
    let _ = Reflect::set(
        &message,
        &JsValue::from_str("key"),
        &key.as_deref().map_or(JsValue::NULL, JsValue::from_str),
    );
    if active.post_message(&message).is_err() {
        dom::log_kind("push: the service worker could not be told");
    }
}

/// `OsRequest::PushUnsubscribe`: the subscription goes, if there is one, and so does
/// the service worker's tag key; the app hears which subscription it was (its pusher
/// goes too).
pub(crate) fn unsubscribe(shell: &Rc<Shell>, request: u64) {
    let weak = Rc::downgrade(shell);
    in_turn(async move {
        let dropped = unsubscribed().await;
        run_from(&weak, Work::PushUnsubscribed { request, dropped });
    });
}

async fn unsubscribed() -> Option<PushSubscription> {
    // Without a registration there is no subscription either: it is the worker's. Not
    // waited for (`getRegistration` answers at once).
    let container = service_worker::container()?;
    let registration = JsFuture::from(container.get_registration())
        .await
        .ok()?
        .dyn_into::<ServiceWorkerRegistration>()
        .ok()?;
    tell_worker(&registration, false);
    let manager = get(&registration, "pushManager")?;
    let existing = call(&manager, "getSubscription", &Array::new())
        .await
        .ok()
        .filter(|subscription| !subscription.is_null() && !subscription.is_undefined())?;
    let dropped = read(&existing);
    if call(&existing, "unsubscribe", &Array::new()).await.is_err() {
        dom::log_kind("push: the subscription could not be dropped");
    }
    dropped
}

/// The page is visible and has the focus: a push's notification for the room it shows
/// is closed at once (`sw.js` always shows one).
pub(crate) fn page_in_front() -> bool {
    dom::document()
        .is_some_and(|document| !document.hidden() && document.has_focus().unwrap_or(false))
}
