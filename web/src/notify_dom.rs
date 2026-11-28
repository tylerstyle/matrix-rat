//! Showing browser notifications and receiving their clicks from the service worker
//! (`sw.js`, docs/WEB-PHASE-2.md §2).
//!
//! Primary path: `ServiceWorkerRegistration.showNotification` (required by Android
//! Chrome, which refuses `new Notification` in a page), passing the bundled 192 px app
//! icon and 96 px white outline badge plus structured `data` so `sw.js`'s
//! `notificationclick` focuses this window and routes the room target back here.
//!
//! Fallback (first visit before the worker activates, or browsers without
//! `navigator.serviceWorker`): `new Notification(title, options)` with an `onclick`
//! handler. If `new Notification` throws (Android Chrome), the failure is logged and
//! shown once (kinds only, never raw error text).

use std::cell::Cell;
use std::rc::Rc;

use js_sys::{Array, Function, Object, Promise, Reflect};
use matrix_rat_engine::engine::{NotificationPermission, ReadyNotices};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{MessageEvent, ServiceWorkerRegistration, Url};

use crate::notify::{self, NoticeData, PreparedNotice};
use crate::shell::{self, Shell, Work};
use crate::{dom, service_worker};

/// Delivers all ready notices and due reminders through the active service worker
/// registration, or through `new Notification` when no worker is active yet. Never asks
/// for permission here (permission is asked only from Settings).
pub(crate) fn deliver(shell: &Rc<Shell>, ready: ReadyNotices) {
    let prepared = notify::prepare_ready(&ready);
    if prepared.is_empty() {
        return;
    }
    let permission = dom::notification_permission();
    if permission != NotificationPermission::Granted {
        shell.run(Work::NotificationPermission(permission));
        return;
    }
    let icon = asset_url(notify::ICON_PATH);
    let badge = asset_url(notify::BADGE_PATH);
    let registration = service_worker::active_registration();
    for item in prepared {
        if let Some(registration) = registration.as_ref()
            && show_via_worker(shell, registration, &item, &icon, &badge)
        {
            continue;
        }
        show_fallback(shell, item, &icon, &badge);
    }
}

/// Handles a `message` event on `navigator.serviceWorker`: verifies same-origin and that
/// `event.source` is our active service worker, parses `{ type: "notice-click", .. }`,
/// raises the window and tells `App` to open the target room or reminder.
pub(crate) fn on_worker_message(shell: &Rc<Shell>, event: &MessageEvent) {
    if shell.stopped() {
        return;
    }
    let Some(page_origin) = dom::window().and_then(|window| window.location().origin().ok()) else {
        return;
    };
    let origin = event.origin();
    if !origin.is_empty() && origin != page_origin {
        return;
    }
    let Ok(source) = Reflect::get(event, &JsValue::from_str("source")) else {
        return;
    };
    if !service_worker::is_our_worker(&source) {
        return;
    }
    let data = event.data();
    if !data.is_object() || data.is_null() {
        return;
    }
    let msg_type = string_prop(&data, "type");
    let kind = string_prop(&data, "kind");
    let room_id = string_prop(&data, "room_id");
    let event_id = string_prop(&data, "event_id");
    let thread = string_prop(&data, "thread");
    let Some(click) = notify::parse_click_message(
        msg_type.as_deref(),
        kind.as_deref(),
        room_id.as_deref(),
        event_id.as_deref(),
        thread.as_deref(),
    ) else {
        return;
    };
    dom::raise();
    shell.run(Work::NoticeClick(click));
}

/// Calls `registration.showNotification(title, options)`. Returns `true` when the call
/// was accepted (its rejection is handled asynchronously without panicking); returns
/// `false` if `showNotification` is missing or threw synchronously so the caller can try
/// the fallback.
fn show_via_worker(
    shell: &Rc<Shell>,
    registration: &ServiceWorkerRegistration,
    item: &PreparedNotice,
    icon: &str,
    badge: &str,
) -> bool {
    let Some(show) = Reflect::get(registration, &JsValue::from_str("showNotification"))
        .ok()
        .and_then(|show| show.dyn_into::<Function>().ok())
    else {
        return false;
    };
    let options = build_options(item, icon, badge);
    let Ok(result) = show.call2(registration, &JsValue::from_str(&item.title), &options) else {
        return false;
    };
    let promise = Promise::resolve(&result);
    let weak = Rc::downgrade(shell);
    wasm_bindgen_futures::spawn_local(async move {
        match JsFuture::from(promise).await {
            Ok(_) => {
                if let Some(shell) = weak.upgrade() {
                    shell.notify_worker_shown();
                }
            }
            Err(_) => {
                if let Some(shell) = weak.upgrade()
                    && shell.notify_worker_rejected()
                {
                    dom::log_kind("a notification could not be shown");
                }
            }
        }
    });
    true
}

/// Fallback when no active service worker registration exists yet: `new Notification` with
/// an `onclick` handler. If the constructor is missing or throws (Android Chrome), notes
/// the failure at most once without panicking.
fn show_fallback(shell: &Rc<Shell>, item: PreparedNotice, icon: &str, badge: &str) {
    let ctor = dom::window()
        .and_then(|window| Reflect::get(&window, &JsValue::from_str("Notification")).ok())
        .and_then(|value| value.dyn_into::<Function>().ok());
    let Some(ctor) = ctor else {
        report_fallback_failed(shell);
        return;
    };
    let options = build_options(&item, icon, badge);
    let args = Array::of2(&JsValue::from_str(&item.title), &options);
    let Ok(notification) = Reflect::construct(&ctor, &args) else {
        report_fallback_failed(shell);
        return;
    };
    let Some(click) = notify::click_from_data(&item.data) else {
        return;
    };
    let weak = Rc::downgrade(shell);
    let clicked = Cell::new(false);
    let notif_handle = notification.clone();
    let handler = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        if clicked.replace(true) {
            return;
        }
        dom::raise();
        if let Some(close) = Reflect::get(&notif_handle, &JsValue::from_str("close"))
            .ok()
            .and_then(|close| close.dyn_into::<Function>().ok())
        {
            let _ = close.call0(&notif_handle);
        }
        let _ = shell::run_from(&weak, Work::NoticeClick(click.clone()));
    });
    let _ = Reflect::set(
        &notification,
        &JsValue::from_str("onclick"),
        handler.as_ref(),
    );
    handler.forget();
}

fn report_fallback_failed(shell: &Rc<Shell>) {
    if let Some(note) = shell.notify_fallback_failed(service_worker::supported()) {
        dom::log_kind(note.log_kind());
        shell.run(Work::NotificationFailed {
            worker_pending: note.worker_pending(),
        });
    }
}

fn build_options(item: &PreparedNotice, icon: &str, badge: &str) -> Object {
    let options = Object::new();
    set_str(&options, "body", &item.body);
    set_str(&options, "icon", icon);
    set_str(&options, "badge", badge);
    let _ = Reflect::set(
        &options,
        &JsValue::from_str("data"),
        &build_data(&item.data),
    );
    options
}

fn build_data(data: &NoticeData) -> Object {
    let obj = Object::new();
    set_str(&obj, "kind", data.kind.as_str());
    set_str(&obj, "room_id", &data.room_id);
    if let Some(event_id) = &data.event_id {
        set_str(&obj, "event_id", event_id);
    } else {
        let _ = Reflect::set(&obj, &JsValue::from_str("event_id"), &JsValue::NULL);
    }
    if let Some(thread) = &data.thread {
        set_str(&obj, "thread", thread);
    } else {
        let _ = Reflect::set(&obj, &JsValue::from_str("thread"), &JsValue::NULL);
    }
    obj
}

fn set_str(target: &Object, key: &str, value: &str) {
    let _ = Reflect::set(target, &JsValue::from_str(key), &JsValue::from_str(value));
}

fn string_prop(target: &JsValue, key: &str) -> Option<String> {
    Reflect::get(target, &JsValue::from_str(key))
        .ok()
        .and_then(|value| value.as_string())
}

/// Resolves a bundled asset path (e.g. `icons/icon-192.png`) against the document's base
/// URL (`<base data-trunk-public-url />`), so it works both at `/` and `/matrix-rat/`.
fn asset_url(path: &str) -> String {
    dom::document()
        .and_then(|document| document.base_uri().ok().flatten())
        .and_then(|base| Url::new_with_base(path, &base).ok())
        .map(|url| url.href())
        .unwrap_or_else(|| path.to_owned())
}
