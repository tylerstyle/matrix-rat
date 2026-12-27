//! The browser's "Notifications when closed" (`Setting::PushWhenClosed`): whether the
//! account's server offers push for this app, the browser's subscription (the shell's:
//! `OsRequest::PushSubscribe`, `OsRequest::PushUnsubscribe`) and this device's pusher
//! (the worker's: `MatrixCmd::Push`). See `crate::push` for what the browser, the server
//! and the gateway agree on.
//!
//! Off until switched on, on each device (`push_when_closed` in the browser's stored
//! settings). Switching on takes a tap: the browser asks for notifications inside it.
//! With the setting on, every session's start subscribes again where the subscription
//! changed or went, and sets the pusher again (the server may have dropped it). Off, a
//! logout, or a session that ended for good drop the subscription and the pusher.
//!
//! Only the account's own server is asked, at each login in the browser, for its
//! `/.well-known/matrix/client`: a server that announces no gateway gets the row greyed
//! with the reason, and nothing else leaves the browser for push.

use super::App;
use crate::matrix::{MatrixCmd, PushCmd, PushEvent};
use crate::notify::NotificationPermission;
use crate::push::{Offer, SubscribeFailure, Subscription, Support};

use super::OsRequest;

/// What the row says while the server is asked.
const CHECKING: &str = "Asking your server whether it offers push for this app.";
/// The brief's words: a server that announces no gateway.
pub(crate) const NOT_OFFERED: &str = "Your server offers no push for this app.";
const UNUSABLE: &str =
    "Your server announces push for this app, but not in a form it can use (its .well-known).";
const UNREACHABLE: &str = "Your server could not be asked about push. Enter asks again.";
const UNREACHABLE_ON: &str = "On; your server could not be asked this time. Enter switches it off.";
const BLOCKED: &str =
    "Notifications are blocked for this site. Allow them in the browser's site settings.";
const NO_NOTIFICATIONS: &str = "This browser offers no notifications here.";
const NOT_REGISTERED: &str =
    "Switched on, but your server did not take this device this time. Enter tries again.";
const NOT_SUBSCRIBED: &str =
    "Switched on, but the browser could not subscribe this time. Enter tries again.";

/// Switching on or off, under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Busy {
    /// The browser subscribes, then the worker sets the pusher.
    On { request: u64, by_user: bool },
    /// The user switched off: the browser drops its subscription, then the worker
    /// removes the pusher.
    Off { request: u64 },
}

/// The setting, what the server offers and what is under way.
#[derive(Default)]
pub(crate) struct PushState {
    /// The setting as stored on this device.
    pub(crate) wanted: bool,
    /// What this browser can do (the terminal's is `Missing`, and the row is not shown).
    support: Support,
    /// The browser's language, for the pusher.
    lang: String,
    /// What the account's server said in this session; `None` until it has.
    offer: Option<Offer>,
    /// The question to the server under way.
    asking: Option<u64>,
    busy: Option<Busy>,
    /// A subscription nobody wants is dropped quietly (the setting is off, or it just
    /// failed): apart from `busy`, so that the row stays as it is and a tap meanwhile
    /// switches as usual (the shell does the browser's work in order).
    tidying: Option<u64>,
    /// The browser is subscribed and the pusher is set, in this session.
    active: bool,
    /// Why the setting, on, did not work at this session's start.
    trouble: Option<&'static str>,
    next_request: u64,
}

impl PushState {
    /// At the start: what is wanted, before anything is known of the browser and the server.
    pub(super) fn new(wanted: bool) -> Self {
        Self {
            wanted,
            ..Self::default()
        }
    }
}

/// Hand-written: the offer names the server (and its `Debug` says nothing of it), the
/// language is the user's.
impl std::fmt::Debug for PushState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushState")
            .field("wanted", &self.wanted)
            .field("support", &self.support)
            .field("offer", &self.offer)
            .field("asking", &self.asking.is_some())
            .field("busy", &self.busy)
            .field("tidying", &self.tidying.is_some())
            .field("active", &self.active)
            .field("trouble", &self.trouble.is_some())
            .finish_non_exhaustive()
    }
}

impl PushState {
    fn next(&mut self) -> u64 {
        self.next_request += 1;
        self.next_request
    }

    /// A session ended: what it had offered, set and asked goes; the setting stays.
    pub(super) fn reset_session(&mut self) {
        let Self {
            offer,
            asking,
            busy,
            tidying,
            active,
            trouble,
            // The setting, and what this browser can do.
            wanted: _,
            support: _,
            lang: _,
            // Counts on: a late answer is not the next session's.
            next_request: _,
        } = self;
        *offer = None;
        *asking = None;
        *busy = None;
        *tidying = None;
        *active = false;
        *trouble = None;
    }
}

/// What the row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PushShown {
    /// The value next to the row.
    pub(crate) value: &'static str,
    /// Said instead of the row's own hint: why it cannot be used, or what went wrong.
    pub(crate) why: Option<&'static str>,
    /// Whether choosing the row does something.
    pub(crate) enabled: bool,
    /// The green dot.
    pub(crate) on: bool,
    /// For the palette, in a few words: the reason a greyed row gives, else the value.
    pub(crate) short: &'static str,
}

impl PushShown {
    fn not(value: &'static str, why: &'static str, short: &'static str) -> Self {
        Self {
            value,
            why: Some(why),
            enabled: false,
            on: false,
            short,
        }
    }
}

impl App {
    /// What the browser can do, and its language: the shell's, once at its start.
    pub fn set_push_support(&mut self, support: Support, lang: &str) {
        self.push.support = support;
        self.push.lang = crate::push::lang_tag(lang);
    }

    /// The row's state, for the settings, the palette and the doctor.
    pub(crate) fn push_shown(&self) -> PushShown {
        const NA: &str = "not available";
        if !self.platform.is_browser() {
            return PushShown::not(NA, "Only the browser app gets these.", "browser only");
        }
        if let Some(why) = self.push.support.reason() {
            let short = match self.push.support {
                Support::IosNotInstalled | Support::IosTooOld => "Home Screen app only",
                Support::Missing | Support::Supported => "not in this browser",
            };
            return PushShown::not(NA, why, short);
        }
        if self.is_demo() {
            return PushShown::not(NA, "The demo has no account to push for.", "no account");
        }
        if self.logged_out || self.user_id.is_none() {
            return PushShown::not(NA, "Log in first.", "log in first");
        }
        match self.notification_permission {
            NotificationPermission::Denied => {
                return PushShown::not("blocked", BLOCKED, "notifications blocked");
            }
            NotificationPermission::Unavailable => {
                return PushShown::not(NA, NO_NOTIFICATIONS, "no notifications here");
            }
            NotificationPermission::Default | NotificationPermission::Granted => {}
        }
        match self.push.busy {
            Some(Busy::On { .. }) => {
                return PushShown::not("turning on…", CHECKING_SWITCH, "turning on…");
            }
            Some(Busy::Off { .. }) => {
                return PushShown::not("turning off…", CHECKING_SWITCH, "turning off…");
            }
            None => {}
        }
        let value = if self.push.active { "on" } else { "off" };
        let switch = PushShown {
            value,
            why: None,
            enabled: true,
            on: self.push.active,
            short: value,
        };
        match &self.push.offer {
            None => PushShown::not("checking…", CHECKING, "checking…"),
            Some(Offer::NotOffered) => PushShown::not(
                "not offered",
                NOT_OFFERED,
                "your server offers no push for this app",
            ),
            Some(Offer::Unusable) => {
                PushShown::not("not offered", UNUSABLE, "your server's offer is unusable")
            }
            // Switched on before: still on as far as this device knows, and it can be
            // switched off (the browser's subscription goes, and the pusher once the
            // server answers again: with its subscription gone it stops by itself).
            // The dot as the row: on, as far as this device knows.
            Some(Offer::Unreachable) if self.push.wanted => PushShown {
                value: "on",
                why: Some(UNREACHABLE_ON),
                on: true,
                short: "on",
                ..switch
            },
            Some(Offer::Unreachable) => PushShown {
                why: Some(UNREACHABLE),
                ..switch
            },
            Some(Offer::Offered(_)) => match self.push.trouble {
                Some(why) if self.push.wanted && !self.push.active => PushShown {
                    value: "not working",
                    why: Some(why),
                    short: "not working",
                    ..switch
                },
                Some(_) | None => switch,
            },
        }
    }

    /// The doctor's line, in the browser.
    pub(super) fn push_doctor(&self) -> Option<crate::doctor::BrowserPush> {
        if !self.platform.is_browser() {
            return None;
        }
        let shown = self.push_shown();
        let unreachable = shown.enabled && self.push.offer == Some(Offer::Unreachable);
        let hint = if unreachable && self.push.wanted {
            Some("your server could not be asked this time; push stays as it was set up")
        } else if unreachable {
            Some("your server could not be asked this time; Enter on it in the settings asks again")
        } else if shown.on {
            None
        } else if !shown.enabled {
            Some(shown.short)
        } else if shown.value == "not working" {
            Some("Enter on it in the settings tries again")
        } else {
            Some("off until switched on in the settings, on this device")
        };
        Some(crate::doctor::BrowserPush {
            value: shown.value,
            hint,
        })
    }

    /// The account's server is asked what it offers (at each login, in the browser).
    pub(super) fn discover_push(&mut self) {
        if !self.platform.is_browser()
            || self.push.support != Support::Supported
            || !self.worker_live()
        {
            return;
        }
        let request = self.push.next();
        self.push.asking = Some(request);
        self.push.offer = None;
        self.send_matrix(MatrixCmd::Push(PushCmd::Discover { request }));
    }

    /// The row was chosen: `delta` 1 switches on, -1 off, 0 the other way.
    pub(super) fn change_push(&mut self, delta: i8) {
        let shown = self.push_shown();
        if !shown.enabled {
            if let Some(why) = shown.why {
                self.show_toast(why);
            }
            return;
        }
        if self.push.offer == Some(Offer::Unreachable) {
            if self.push.wanted && delta <= 0 {
                self.save_push(false);
                self.unsubscribe_push();
            } else if !self.push.wanted {
                self.show_toast("Asking your server again…");
                self.discover_push();
            }
            return;
        }
        let on = if delta == 0 {
            !self.push.active
        } else {
            delta > 0
        };
        if on {
            if !self.push.active {
                self.save_push(true);
                self.subscribe_push(true);
            }
        } else if self.push.active || self.push.wanted {
            self.save_push(false);
            self.unsubscribe_push();
        }
    }

    fn save_push(&mut self, wanted: bool) {
        self.push.wanted = wanted;
        self.save_setting("push_when_closed", wanted);
    }

    /// The browser subscribes with the gateway's key: inside the gesture `by_user`,
    /// where it first asks for notifications if they are not allowed yet.
    fn subscribe_push(&mut self, by_user: bool) {
        let Some(Offer::Offered(gateway)) = &self.push.offer else {
            return;
        };
        let key = *gateway.vapid_public_key();
        let request = self.push.next();
        self.push.busy = Some(Busy::On { request, by_user });
        self.push.trouble = None;
        self.os_requests
            .push(OsRequest::PushSubscribe { request, key });
    }

    /// The user switched off: the browser drops its subscription; the pusher goes once
    /// the shell has said which one it was.
    fn unsubscribe_push(&mut self) {
        let request = self.push.next();
        self.push.busy = Some(Busy::Off { request });
        self.push.active = false;
        self.push.trouble = None;
        self.os_requests
            .push(OsRequest::PushUnsubscribe { request });
    }

    /// A subscription nobody wants goes quietly, with its pusher: the row shows no
    /// switching, and nothing is said.
    fn tidy_push(&mut self) {
        let request = self.push.next();
        self.push.tidying = Some(request);
        self.push.active = false;
        self.os_requests
            .push(OsRequest::PushUnsubscribe { request });
    }

    /// The shell's answer to [`OsRequest::PushSubscribe`].
    pub fn on_push_subscribed(
        &mut self,
        request: u64,
        result: Result<Subscription, SubscribeFailure>,
    ) {
        let Some(Busy::On {
            request: asked,
            by_user,
        }) = self.push.busy
        else {
            return;
        };
        if asked != request {
            return;
        }
        self.dirty = true;
        match result {
            Ok(subscription) => {
                let gateway = match &self.push.offer {
                    Some(Offer::Offered(gateway)) if !self.logged_out => gateway.clone(),
                    Some(_) | None => {
                        self.push.busy = None;
                        return;
                    }
                };
                self.send_matrix(MatrixCmd::Push(PushCmd::Register {
                    request,
                    gateway,
                    subscription,
                    lang: self.push.lang.clone(),
                }));
            }
            Err(failure) => {
                self.push.busy = None;
                tracing::info!(?failure, "the browser did not subscribe for pushes");
                if by_user {
                    self.save_push(false);
                    self.show_toast(failure.text());
                } else if failure == SubscribeFailure::NotAllowed {
                    // Not allowed any more (the site's permission was taken back): off
                    // until a tap switches it on again.
                    self.save_push(false);
                } else {
                    self.push.trouble = Some(NOT_SUBSCRIBED);
                }
            }
        }
    }

    /// The shell's answer to [`OsRequest::PushUnsubscribe`]: the subscription it
    /// dropped, if there was one.
    pub fn on_push_unsubscribed(&mut self, request: u64, dropped: Option<Subscription>) {
        let tidy = self.push.tidying == Some(request);
        let by_user = self.push.busy == Some(Busy::Off { request });
        if !tidy && !by_user {
            return;
        }
        if tidy {
            self.push.tidying = None;
        }
        self.dirty = true;
        if self.logged_out || self.user_id.is_none() {
            // No session to tell: the gateway hears from the push service that the
            // subscription is gone, and the server drops the pusher.
            if by_user {
                self.push.busy = None;
            }
            return;
        }
        let pushkey = dropped.map(|subscription| subscription.pushkey().to_owned());
        if tidy {
            // Only a subscription the browser had has a pusher to remove; the worker's
            // answer is not waited for (no request of the row's is under way for it).
            if let Some(pushkey) = pushkey {
                self.send_matrix(MatrixCmd::Push(PushCmd::Unregister {
                    request,
                    pushkey: Some(pushkey),
                }));
            }
            return;
        }
        // Without one dropped here, the worker removes the pusher it set in this
        // session, if any.
        self.send_matrix(MatrixCmd::Push(PushCmd::Unregister { request, pushkey }));
    }

    /// Notifications were allowed and are not any more (taken back in the browser's
    /// site settings while the app runs): its pushes could show nothing, so the setting
    /// is off at once, and the subscription and the pusher go. Not while the user's own
    /// switching on waits for the browser: its answer says how that went.
    pub(super) fn on_push_permission_lost(&mut self) {
        match self.push.busy {
            Some(Busy::On { by_user: true, .. }) | Some(Busy::Off { .. }) => return,
            // The start's subscribing again: its answer is dropped.
            Some(Busy::On { by_user: false, .. }) => self.push.busy = None,
            None if !self.push.wanted && !self.push.active => return,
            None => {}
        }
        self.push.trouble = None;
        if self.push.wanted {
            self.save_push(false);
        }
        self.tidy_push();
    }

    /// The service worker said that the browser changed the subscription (it may have
    /// made a new one itself): the pusher is set again for the one there is now.
    pub fn on_push_changed(&mut self) {
        if self.push.busy.is_none()
            && self.push.wanted
            && self.notification_permission == NotificationPermission::Granted
            && matches!(self.push.offer, Some(Offer::Offered(_)))
        {
            self.push.active = false;
            self.subscribe_push(false);
        }
    }

    pub(super) fn on_push_event(&mut self, event: PushEvent) {
        match event {
            PushEvent::Offer { request, offer } => self.on_push_offer(request, offer),
            PushEvent::Registered { request, result } => {
                let Some(Busy::On {
                    request: asked,
                    by_user,
                }) = self.push.busy
                else {
                    return;
                };
                if asked != request {
                    return;
                }
                self.push.busy = None;
                match result {
                    Ok(()) => {
                        self.push.active = true;
                        if by_user {
                            self.show_toast(
                                "Notifications when closed: on. They show the room and the sender, never the text",
                            );
                        }
                    }
                    Err(why) if by_user => {
                        // The browser's subscription is of no use without the pusher.
                        self.save_push(false);
                        self.tidy_push();
                        self.show_toast(why);
                    }
                    Err(_) => self.push.trouble = Some(NOT_REGISTERED),
                }
            }
            PushEvent::Unregistered { request, result } => {
                // A tidy-up's answer is not one of these: it is not waited for.
                if self.push.busy != Some(Busy::Off { request }) {
                    return;
                }
                self.push.busy = None;
                match result {
                    Ok(()) => self.show_toast("Notifications when closed: off"),
                    Err(why) => self.show_toast(why),
                }
            }
        }
    }

    /// What the server offers decides what the start does: with the setting on, the
    /// browser subscribes again (or keeps its subscription) and the pusher is set
    /// again; otherwise a subscription left from before is dropped, with its pusher.
    fn on_push_offer(&mut self, request: u64, offer: Offer) {
        if self.push.asking != Some(request) || self.logged_out {
            return;
        }
        self.push.asking = None;
        self.push.offer = Some(offer.clone());
        if self.push.busy.is_some() {
            return;
        }
        let granted = self.notification_permission == NotificationPermission::Granted;
        match offer {
            Offer::Offered(_) if self.push.wanted && granted => self.subscribe_push(false),
            Offer::Offered(_) if self.push.wanted => {
                // Notifications are not allowed any more: off until a tap asks again.
                self.save_push(false);
                self.tidy_push();
            }
            // Nothing to keep: what a subscription of before would get is dropped (the
            // browser's own, without a request to the server when there is none).
            Offer::Offered(_) | Offer::NotOffered | Offer::Unusable => self.tidy_push(),
            // The pusher of before may well work: nothing is changed.
            Offer::Unreachable => {}
        }
    }

    /// The user logs out, or the session ended for good: this device is gone, so is
    /// its subscription, and the setting is off for the next account here. (The worker
    /// removes the pusher before it logs out.)
    pub(super) fn forget_push(&mut self) {
        if !self.platform.is_browser() {
            return;
        }
        self.push.reset_session();
        if self.push.wanted {
            self.save_push(false);
        }
        if self.push.support == Support::Supported {
            self.tidy_push();
        }
    }
}

#[cfg(test)]
impl App {
    /// The server offered `offer`, and the browser is asked to subscribe with it.
    pub(super) fn on_push_offer_for_test(&mut self, offer: Offer) {
        self.push.offer = Some(offer);
        self.subscribe_push(false);
    }
}

/// While switching: the row waits for the browser or the server.
const CHECKING_SWITCH: &str = "Waiting for the browser and your server.";

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(PushState {
    wanted,
    support,
    lang,
    offer,
    asking,
    busy,
    tidying,
    active,
    trouble,
    next_request,
});

#[cfg(test)]
mod tests;
