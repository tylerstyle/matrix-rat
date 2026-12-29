//! Showing browser notifications, clearing them when a room is opened, and receiving
//! clicks / session-owner probes from the service worker (`sw.js`,
//! docs/developers/WEB-PHASE-2.md §2).
//!
//! Primary path: `ServiceWorkerRegistration.showNotification` (required by Android
//! Chrome, which refuses `new Notification` in a page), passing the bundled 192 px app
//! icon, 96 px white outline badge, an opaque per-room/per-reminder `tag` with
//! `renotify: true`, and structured `data` so `sw.js`'s `notificationclick` probes for
//! the live session window (or opens the app) and routes the room target back here.
//!
//! While the service worker is installing on a first visit, delivery waits up to 10 s for
//! `navigator.serviceWorker.ready` before falling back to `new Notification`.
//!
//! Fallback (browsers without `navigator.serviceWorker`, or when registration failed):
//! `new Notification(title, options)` wired to a single shared `onclick`/`onclose`
//! closure pair owned by [`NotifyDom`] (dropped on `Shell::stop`, zero leaked closures
//! per notification).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;
use std::time::Duration;

use js_sys::{Array, Function, Object, Promise, Reflect};
use matrix_rat_engine::engine::{NotificationPermission, ReadyNotices};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{MessageEvent, ServiceWorkerRegistration, Url};

use crate::listener::on;
use crate::notify::{
    self, NOTICE_KEY_BYTES, NOTICE_KEY_STORAGE, NoticeData, NoticeKeyStore, PreparedNotice,
    StorageRead,
};
use crate::shell::{self, STOPPED, Shell, Work};
use crate::{dom, push, push_dom, service_worker};

thread_local! {
    /// Per-tab resolver for `mr.notice_key` (reads storage first; uses in-tab cache only
    /// when storage is refused; cleared on `LoggedOut` / `NeedLogin` / shell stop).
    static NOTICE_KEY_STORE: RefCell<NoticeKeyStore> = RefCell::new(NoticeKeyStore::default());
    /// Live shell attached to this page, if one is running. While `None`, the page-wide
    /// `serviceWorker` listener still answers `notice-probe` immediately: with
    /// `{ owns: false, ready: false, pending: true }` while startup/lock/takeover has not
    /// yet decided ownership, and `{ owns: false, ready: false, pending: false }` for
    /// `?demo`, "Open elsewhere / Use here", or stopped pages.
    static ACTIVE_SHELL: RefCell<Option<Weak<Shell>>> = const { RefCell::new(None) };
    /// `true` from `start()` (non-demo) or "Use here" click until this page either attaches
    /// a shell or learns it will not own the session (lock held elsewhere / stopped).
    static OWNERSHIP_PENDING: Cell<bool> = const { Cell::new(false) };
    /// Guard so the single page-wide `navigator.serviceWorker` `message` listener is
    /// installed once from `start.rs`.
    static WORKER_LISTENER_INSTALLED: Cell<bool> = const { Cell::new(false) };
}

/// Marks whether this page is still deciding session ownership (fonts, Web Locks, waiting
/// for a previous page's worker, or `Shell::start` before `attach_shell`).
pub(crate) fn set_ownership_pending(pending: bool) {
    OWNERSHIP_PENDING.set(pending);
}

/// Installs the page-wide `navigator.serviceWorker` `message` listener once, before fonts
/// or Web Locks, so even pages without a running shell ("Use here" / starting / stopped)
/// answer `notice-probe` immediately instead of timing out.
pub(crate) fn install_worker_message_listener() {
    if WORKER_LISTENER_INSTALLED.replace(true) {
        return;
    }
    let Some(container) = service_worker::container() else {
        return;
    };
    let _ = on(&container, "message", |event| {
        if let Some(msg) = event.dyn_ref::<MessageEvent>() {
            on_worker_message(msg);
        }
    });
}

/// Attaches the active `Shell` to the page-wide `serviceWorker` listener.
pub(crate) fn attach_shell(shell: &Rc<Shell>) {
    install_worker_message_listener();
    OWNERSHIP_PENDING.set(false);
    ACTIVE_SHELL.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            *slot = Some(Rc::downgrade(shell));
        }
    });
}

/// Detaches the active `Shell` when it stops (the listener stays alive and answers
/// `{ owns: false, ready: false, pending: false }`).
pub(crate) fn detach_shell() {
    OWNERSHIP_PENDING.set(false);
    ACTIVE_SHELL.with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            *slot = None;
        }
    });
}

/// Drops any in-tab fallback notification tag key on `LoggedOut`, `NeedLogin`, or session
/// stop so a subsequent login in the same tab never reuses the previous session's key.
pub(crate) fn clear_notice_key_cache() {
    NOTICE_KEY_STORE.with(|store| {
        if let Ok(mut store) = store.try_borrow_mut() {
            store.clear();
        }
    });
}

fn read_storage_notice_key() -> StorageRead {
    let Some(window) = dom::window() else {
        return StorageRead::Refused;
    };
    let Ok(Some(storage)) = window.local_storage() else {
        return StorageRead::Refused;
    };
    match storage.get_item(NOTICE_KEY_STORAGE) {
        Ok(Some(raw)) => StorageRead::Present(raw),
        Ok(None) => StorageRead::Missing,
        Err(_) => StorageRead::Refused,
    }
}

fn write_storage_notice_key(encoded: &str) -> bool {
    dom::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .is_some_and(|s| s.set_item(NOTICE_KEY_STORAGE, encoded).is_ok())
}

fn fill_crypto_random(buf: &mut [u8; NOTICE_KEY_BYTES]) -> bool {
    // No `Math.random()` fallback: without cryptographic randomness from
    // `crypto.getRandomValues`, notifications are shown without tags rather than with a
    // weak tag key.
    dom::window()
        .and_then(|w| w.crypto().ok())
        .and_then(|c| c.get_random_values_with_u8_array(buf).ok())
        .is_some()
}

pub(crate) fn existing_notice_key() -> Option<[u8; NOTICE_KEY_BYTES]> {
    NOTICE_KEY_STORE.with(|store| {
        store
            .try_borrow_mut()
            .ok()?
            .existing(read_storage_notice_key)
    })
}

pub(crate) fn get_or_create_notice_key() -> Option<[u8; NOTICE_KEY_BYTES]> {
    NOTICE_KEY_STORE.with(|store| {
        store.try_borrow_mut().ok()?.get_or_create(
            read_storage_notice_key,
            write_storage_notice_key,
            fill_crypto_random,
        )
    })
}

/// How long notification delivery waits for `navigator.serviceWorker.ready` while the
/// worker is still installing (e.g. Android Chrome's first visit).
const WORKER_READY_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum untagged fallback `Notification` handles kept when `crypto.getRandomValues`
/// is unavailable; older ones are closed so the queue never grows without bound.
const MAX_FALLBACK_UNTAGGED: usize = 20;

/// Per-shell DOM state for fallback `Notification` instances: one shared click handler,
/// one shared close handler, and active fallback handles keyed by opaque tag so nothing
/// grows per notification and every closure drops cleanly when the shell stops.
#[derive(Default)]
pub(crate) struct NotifyDom {
    on_click: Option<Closure<dyn FnMut(JsValue)>>,
    on_close: Option<Closure<dyn FnMut(JsValue)>>,
    fallback_by_tag: HashMap<String, JsValue>,
    fallback_untagged: VecDeque<JsValue>,
    /// How often they were all taken away: nobody was logged in any more, or the page stopped.
    /// One that has waited since before the last time ([`deliver`]) is of a login that is over.
    cleared: u64,
}

impl NotifyDom {
    /// Drops the shared closures and closes/releases all tracked fallback notifications.
    pub(crate) fn clear(&mut self) {
        let handles: Vec<JsValue> = self
            .fallback_by_tag
            .drain()
            .map(|(_, v)| v)
            .chain(self.fallback_untagged.drain(..))
            .collect();
        for notif in handles {
            detach_handlers(&notif);
            close_notification(&notif);
        }
        self.on_click = None;
        self.on_close = None;
        self.cleared = self.cleared.wrapping_add(1);
    }

    pub(crate) fn times_cleared(&self) -> u64 {
        self.cleared
    }

    fn ensure_handlers(&mut self, shell: &Rc<Shell>) {
        if self.on_click.is_none() {
            let weak = Rc::downgrade(shell);
            self.on_click = Some(Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
                let target = event_notification(&event);
                let Some(target) = target else {
                    return;
                };
                let tag = string_prop(&target, "tag").filter(|t| !t.is_empty());
                let click = click_from_js_notification(&target);
                detach_handlers(&target);
                if let Some(shell) = weak.upgrade() {
                    shell.remove_fallback_notification(tag.as_deref(), &target);
                }
                close_notification(&target);
                if let Some(click) = click {
                    dom::raise();
                    let _ = shell::run_from(&weak, Work::NoticeClick(click));
                }
            }));
        }
        if self.on_close.is_none() {
            let weak = Rc::downgrade(shell);
            self.on_close = Some(Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
                let Some(target) = event_notification(&event) else {
                    return;
                };
                let tag = string_prop(&target, "tag").filter(|t| !t.is_empty());
                detach_handlers(&target);
                if let Some(shell) = weak.upgrade() {
                    shell.remove_fallback_notification(tag.as_deref(), &target);
                }
            }));
        }
    }

    pub(crate) fn register_fallback(
        &mut self,
        shell: &Rc<Shell>,
        tag: Option<String>,
        notification: JsValue,
    ) {
        self.ensure_handlers(shell);
        if let Some(tag) = tag {
            if let Some(prev) = self.fallback_by_tag.insert(tag, notification.clone())
                && !Object::is(&prev, &notification)
            {
                detach_handlers(&prev);
            }
        } else {
            while self.fallback_untagged.len() >= MAX_FALLBACK_UNTAGGED {
                if let Some(oldest) = self.fallback_untagged.pop_front() {
                    detach_handlers(&oldest);
                    close_notification(&oldest);
                }
            }
            self.fallback_untagged.push_back(notification.clone());
        }
        if let Some(handler) = &self.on_click {
            let _ = Reflect::set(
                &notification,
                &JsValue::from_str("onclick"),
                handler.as_ref(),
            );
        }
        if let Some(handler) = &self.on_close {
            let _ = Reflect::set(
                &notification,
                &JsValue::from_str("onclose"),
                handler.as_ref(),
            );
        }
    }

    pub(crate) fn remove_fallback(&mut self, tag: Option<&str>, target: &JsValue) {
        if let Some(tag) = tag {
            if self
                .fallback_by_tag
                .get(tag)
                .is_some_and(|existing| Object::is(existing, target))
            {
                self.fallback_by_tag.remove(tag);
            }
        } else {
            self.fallback_untagged
                .retain(|existing| !Object::is(existing, target));
        }
    }

    pub(crate) fn take_fallback_for_tag(&mut self, tag: &str) -> Option<JsValue> {
        self.fallback_by_tag.remove(tag)
    }
}

/// Delivers all ready notices and due reminders through the active service worker
/// registration, waiting up to 10 s for `navigator.serviceWorker.ready` while the worker
/// is installing, or falling back to `new Notification` when no worker is available.
/// Never asks for permission here (permission is asked only from Settings).
pub(crate) fn deliver(shell: &Rc<Shell>, ready: ReadyNotices) {
    if ready.items.is_empty() && ready.reminders.is_empty() {
        return;
    }
    let permission = dom::notification_permission();
    if permission != NotificationPermission::Granted {
        shell.run(Work::NotificationPermission(permission));
        return;
    }
    let key = get_or_create_notice_key();
    let prepared = notify::prepare_ready(key.as_ref(), &ready);
    if prepared.is_empty() {
        return;
    }
    let icon = asset_url(notify::ICON_PATH);
    let badge = asset_url(notify::BADGE_PATH);
    if let Some(registration) = service_worker::active_registration() {
        deliver_with_registration(shell, Some(&registration), prepared, &icon, &badge);
        return;
    }
    if service_worker::supported() && !service_worker::registration_failed() {
        // First visit while `sw.js` is installing: wait for `navigator.serviceWorker.ready`
        // (bounded to 10 s) so Android Chrome shows the notification instead of dropping it.
        // (Not known only while the shell changes them: then none is shown, for one that was taken
        // away could not be told.)
        let Some(cleared) = shell.notifications_cleared() else {
            return;
        };
        let weak = Rc::downgrade(shell);
        wasm_bindgen_futures::spawn_local(async move {
            let registration = service_worker::wait_ready(WORKER_READY_TIMEOUT).await;
            let Some(shell) = weak.upgrade() else {
                return;
            };
            // Nor if all notifications were taken away meanwhile, for nobody is logged in here
            // any more (`page::nobody_logged_in`): whoever sits here now is not to read it. A
            // login that only has to be confirmed with its password goes on, and so does this.
            if shell.stopped() || shell.notifications_cleared() != Some(cleared) {
                return;
            }
            let permission = dom::notification_permission();
            if permission != NotificationPermission::Granted {
                shell.run(Work::NotificationPermission(permission));
                return;
            }
            deliver_with_registration(&shell, registration.as_ref(), prepared, &icon, &badge);
        });
        return;
    }
    deliver_with_registration(shell, None, prepared, &icon, &badge);
}

fn deliver_with_registration(
    shell: &Rc<Shell>,
    registration: Option<&ServiceWorkerRegistration>,
    prepared: Vec<PreparedNotice>,
    icon: &str,
    badge: &str,
) {
    for item in prepared {
        if let Some(registration) = registration
            && show_via_worker(shell, registration, &item, icon, badge)
        {
            continue;
        }
        show_fallback(shell, item, icon, badge);
    }
}

/// Closes any notifications belonging to `room_id` (both service-worker notifications
/// matching its opaque room tag and any fallback `Notification`), leaving other rooms'
/// notifications and reminders untouched.
pub(crate) fn close_room_notifications(shell: &Rc<Shell>, room_id: &str) {
    let Some(key) = existing_notice_key() else {
        return;
    };
    let tag = notify::room_tag(&key, room_id);
    if let Some(fallback) = shell.take_fallback_notification(&tag) {
        detach_handlers(&fallback);
        close_notification(&fallback);
    }
    if let Some(registration) = service_worker::active_registration() {
        close_shown(&registration, Some(&tag));
    }
}

/// Closes every notification of the app's, whatever room or reminder it is about: nobody
/// is logged in any more. At a logout the page loads again right after, maybe before the
/// browser has listed them; the start that then finds no session closes what is left.
pub(crate) fn close_all_notifications(shell: &Rc<Shell>) {
    shell.close_fallback_notifications();
    if let Some(registration) = service_worker::active_registration() {
        close_shown(&registration, None);
        return;
    }
    // A start: this page has not registered the worker yet, an earlier one may have.
    wasm_bindgen_futures::spawn_local(async {
        if let Some(registration) = service_worker::kept_registration().await {
            close_shown(&registration, None);
        }
    });
}

/// Closes the notifications shown through `registration`: the ones with `tag`, or all.
fn close_shown(registration: &ServiceWorkerRegistration, tag: Option<&str>) {
    let Some(get_notifications) =
        Reflect::get(registration, &JsValue::from_str("getNotifications"))
            .ok()
            .and_then(|value| value.dyn_into::<Function>().ok())
    else {
        return;
    };
    let filter = Object::new();
    if let Some(tag) = tag {
        set_str(&filter, "tag", tag);
    }
    let Ok(result) = get_notifications.call1(registration, &filter) else {
        return;
    };
    let promise = Promise::resolve(&result);
    wasm_bindgen_futures::spawn_local(async move {
        let Ok(list) = JsFuture::from(promise).await else {
            return;
        };
        let Ok(array) = list.dyn_into::<Array>() else {
            return;
        };
        for item in array.iter() {
            close_notification(&item);
        }
    });
}

/// Handles a `message` event on `navigator.serviceWorker`: verifies same-origin and that
/// `event.source` is our active service worker, answers `{ type: "notice-probe" }` over
/// the transferred `MessageChannel` port with whether this page owns the live session
/// (answering `{ owns: false, ready: false }` even before a shell starts, while sitting
/// on "Open elsewhere / Use here", or after stop), and routes `{ type: "notice-click", .. }`
/// to `App` when this page owns the session, as it does the words about pushes
/// (`push-changed`, `push-shown`).
fn on_worker_message(event: &MessageEvent) {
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
    let shell = ACTIVE_SHELL.with(|slot| {
        slot.try_borrow()
            .ok()
            .and_then(|slot| slot.as_ref().and_then(Weak::upgrade))
    });
    if msg_type.as_deref() == Some(notify::PROBE_MESSAGE_TYPE) {
        reply_to_probe(shell.as_ref(), event);
        return;
    }
    let Some(shell) = shell else {
        return;
    };
    if !shell.owns_session() {
        return;
    }
    match msg_type.as_deref() {
        // The browser made a new subscription itself: its pusher is set again.
        Some(push::CHANGED_MESSAGE_TYPE) => {
            shell.run(Work::PushChanged);
            return;
        }
        // A push's notification is always shown, also for the room in front of the
        // user: that one goes again at once. The badge the worker set from the push's
        // count is the page's to write again (it knows what has been read since).
        Some(push::SHOWN_MESSAGE_TYPE) => {
            shell.run(Work::PushShown);
            if push_dom::page_in_front() {
                shell.close_open_room_notifications();
            }
            return;
        }
        Some(_) | None => {}
    }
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

fn reply_to_probe(shell: Option<&Rc<Shell>>, event: &MessageEvent) {
    let Ok(ports_val) = Reflect::get(event, &JsValue::from_str("ports")) else {
        return;
    };
    let Ok(ports) = ports_val.dyn_into::<Array>() else {
        return;
    };
    if ports.length() == 0 {
        return;
    }
    let port = ports.get(0);
    let Some(post) = Reflect::get(&port, &JsValue::from_str("postMessage"))
        .ok()
        .and_then(|f| f.dyn_into::<Function>().ok())
    else {
        return;
    };
    let reply = Object::new();
    let stopped = STOPPED.load(Ordering::Relaxed);
    let owns = !stopped && shell.is_some_and(|s| s.owns_session());
    let ready = owns && shell.is_some_and(|s| s.notice_click_ready());
    let pending = !stopped && !owns && OWNERSHIP_PENDING.get();
    let _ = Reflect::set(
        &reply,
        &JsValue::from_str("owns"),
        &JsValue::from_bool(owns),
    );
    let _ = Reflect::set(
        &reply,
        &JsValue::from_str("ready"),
        &JsValue::from_bool(ready),
    );
    let _ = Reflect::set(
        &reply,
        &JsValue::from_str("pending"),
        &JsValue::from_bool(pending),
    );
    let _ = post.call1(&port, &reply);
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

/// Fallback when no service worker is available or registration failed: `new Notification`
/// wired to the single shared click/close closures on `Shell`. If the constructor is
/// missing or throws (Android Chrome), notes the failure at most once without panicking.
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
    shell.register_fallback_notification(item.tag, notification);
}

fn report_fallback_failed(shell: &Rc<Shell>) {
    if let Some(note) = shell.notify_fallback_failed(
        service_worker::supported(),
        service_worker::registration_failed(),
    ) {
        dom::log_kind(note.log_kind());
        shell.run(Work::NotificationFailed(note.failure()));
    }
}

fn event_notification(event: &JsValue) -> Option<JsValue> {
    if !event.is_object() || event.is_null() {
        return None;
    }
    for prop in ["currentTarget", "target"] {
        if let Ok(target) = Reflect::get(event, &JsValue::from_str(prop))
            && target.is_object()
            && !target.is_null()
        {
            return Some(target);
        }
    }
    None
}

fn click_from_js_notification(notification: &JsValue) -> Option<notify::NoticeClick> {
    let data = Reflect::get(notification, &JsValue::from_str("data")).ok()?;
    if !data.is_object() || data.is_null() {
        return None;
    }
    let kind = string_prop(&data, "kind");
    let room_id = string_prop(&data, "room_id");
    let event_id = string_prop(&data, "event_id");
    let thread = string_prop(&data, "thread");
    notify::parse_click_message(
        Some(notify::CLICK_MESSAGE_TYPE),
        kind.as_deref(),
        room_id.as_deref(),
        event_id.as_deref(),
        thread.as_deref(),
    )
}

fn detach_handlers(notification: &JsValue) {
    let _ = Reflect::set(notification, &JsValue::from_str("onclick"), &JsValue::NULL);
    let _ = Reflect::set(notification, &JsValue::from_str("onclose"), &JsValue::NULL);
}

fn close_notification(notification: &JsValue) {
    if let Some(close) = Reflect::get(notification, &JsValue::from_str("close"))
        .ok()
        .and_then(|close| close.dyn_into::<Function>().ok())
    {
        let _ = close.call0(notification);
    }
}

fn build_options(item: &PreparedNotice, icon: &str, badge: &str) -> Object {
    let options = Object::new();
    set_str(&options, "body", &item.body);
    set_str(&options, "icon", icon);
    set_str(&options, "badge", badge);
    // Only set `tag` and `renotify` when a cryptographically keyed tag is present
    // (`renotify: true` without `tag` throws `TypeError` per the Notifications spec).
    if let Some(tag) = &item.tag {
        set_str(&options, "tag", tag);
        let _ = Reflect::set(&options, &JsValue::from_str("renotify"), &JsValue::TRUE);
    }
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
