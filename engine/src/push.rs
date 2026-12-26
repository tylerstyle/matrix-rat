//! Notifications for the browser app while it is closed (Web Push): what the browser
//! app and the push gateway agree on.
//!
//! The browser app subscribes with its browser's push service and registers a pusher on
//! the user's homeserver; the homeserver hands each notification to the gateway
//! (`matrix-rat push-gateway`, [`gateway`]), which encrypts a small part of it for that
//! browser alone and hands it to the push service. The pusher follows Sygnal's webpush
//! convention, so that other gateways could serve it too:
//!
//! - kind `http`, app id [`APP_ID`];
//! - pushkey: the subscription's `p256dh` key (base64url, 65 bytes uncompressed);
//! - data: `url`, the gateway's [`NOTIFY_PATH`] at the server, and [`WebPushData`]:
//!   the push service's `endpoint` and the subscription's `auth` secret (base64url).
//!
//! A server that runs the gateway says so in its `/.well-known/matrix/client` under
//! [`WELL_KNOWN_KEY`]: `{"url": "https://…/_matrix/push/v1/notify",
//! "vapid_public_key": "<base64url>"}`. What reaches the browser is a [`Payload`]: who
//! wrote in which room, never what.
//!
//! The browser's half: what the server announces ([`Offer`]), what the browser can do
//! ([`Support`]), the subscription it gives ([`Subscription`]) and the pusher made of
//! them ([`pusher`]). The service worker (`web/sw.js`) reads the payload.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::{URL_SAFE_NO_PAD, URL_SAFE_NO_PAD_INDIFFERENT};
use matrix_sdk::ruma::api::client::push::{Pusher, PusherIds, PusherInit, PusherKind};
use matrix_sdk::ruma::push::HttpPusherData;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;

#[cfg(not(target_family = "wasm"))]
pub mod gateway;

/// The app id of the browser app's pushers. The gateway serves no other.
pub const APP_ID: &str = "de.tergelius.matrix_rat.web";

/// The key in the server's `/.well-known/matrix/client` that announces a gateway.
pub const WELL_KNOWN_KEY: &str = "de.tergelius.matrix_rat.push";

/// Where a push gateway takes notifications (the Push Gateway API, v1).
pub const NOTIFY_PATH: &str = "/_matrix/push/v1/notify";

/// The largest [`Payload`] in bytes, before it is encrypted. A push service takes 4096
/// bytes; the encryption adds 103 and the rest stays free.
// The gateway writes the payload and the service worker reads it; the browser build
// has neither in Rust.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
pub const MAX_PAYLOAD: usize = 3072;

/// What a pusher's `data` holds besides the gateway's `url`: where the browser's push
/// service takes messages for this subscription, and its authentication secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebPushData {
    /// The subscription's endpoint (an `https` URL of the push service).
    pub endpoint: String,
    /// The subscription's `auth` secret, base64url (16 bytes).
    pub auth: String,
}

/// Hand-written: the endpoint names the browser at its push service, and the secret is
/// one.
impl fmt::Debug for WebPushData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WebPushData")
    }
}

/// What the gateway sends to the browser, as JSON, encrypted for it: enough to say who
/// wrote in which room and to open it, never the message. A field is left out when the
/// server did not say it. The names are cleaned of control characters and cut short.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_display_name: Option<String>,
    /// The user's unread count as the server counts it (for the app's badge).
    #[serde(default)]
    pub unread: u64,
}

/// Hand-written: ids and names are private; whether they are there is not.
impl fmt::Debug for Payload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Payload")
            .field("room_id", &self.room_id.is_some())
            .field("event_id", &self.event_id.is_some())
            .field("room_name", &self.room_name.is_some())
            .field("sender_display_name", &self.sender_display_name.is_some())
            .field("unread", &self.unread)
            .finish()
    }
}

/// The largest `/.well-known/matrix/client` that is read: a server's holds a few hundred
/// bytes.
pub const MAX_WELL_KNOWN: usize = 64 * 1024;

/// The longest address taken for a gateway or a push service's endpoint.
pub const MAX_URL: usize = 2048;

/// The largest subscription read from the browser (`PushSubscription.toJSON()`): an
/// endpoint and two keys.
pub const MAX_SUBSCRIPTION: usize = 8 * 1024;

/// A P-256 public key, uncompressed (SEC1: `0x04`, then x and y): the gateway's VAPID key
/// and a subscription's `p256dh`.
pub const KEY_LEN: usize = 65;

/// A subscription's authentication secret.
pub const AUTH_LEN: usize = 16;

/// How the pusher names the app in other clients' lists of pushers.
pub const APP_DISPLAY_NAME: &str = "matrix-rat";

/// How the pusher names the device: as the browser app names its sessions when it logs
/// in.
pub const DEVICE_DISPLAY_NAME: &str = "matrix-rat web";

/// The longest language tag put into a pusher (BCP 47 allows more, browsers give less).
const MAX_LANG: usize = 35;

/// The bytes of `text`, if it is base64url of at most `max` bytes, with or without its
/// padding (browsers write it either way). Longer text is not decoded at all.
fn decode(text: &str, max: usize) -> Option<Vec<u8>> {
    if text.len() > max.div_ceil(3) * 4 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD_INDIFFERENT.decode(text).ok()?;
    (bytes.len() <= max).then_some(bytes)
}

/// An uncompressed P-256 public key in base64url, by its shape: the browser checks the
/// curve when it subscribes, the gateway when it encrypts.
fn p256_key(text: &str) -> Option<[u8; KEY_LEN]> {
    let key: [u8; KEY_LEN] = decode(text, KEY_LEN)?.try_into().ok()?;
    (key[0] == 0x04).then_some(key)
}

/// An `https` address with a host and without a user, a password or a fragment.
fn https_url(text: &str) -> Option<Url> {
    if text.len() > MAX_URL {
        return None;
    }
    let url = Url::parse(text).ok()?;
    let fine = url.scheme() == "https"
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none();
    fine.then_some(url)
}

/// A push gateway that the account's server announces: where its homeserver hands the
/// notifications, and the key a browser subscribes with (VAPID's
/// `applicationServerKey`).
#[derive(Clone, PartialEq, Eq)]
pub struct Gateway {
    url: String,
    vapid_public_key: [u8; KEY_LEN],
}

/// Hand-written: the address names the user's server.
impl fmt::Debug for Gateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Gateway")
    }
}

impl Gateway {
    /// The announcement, checked: an `https` address of the gateway's [`NOTIFY_PATH`]
    /// with no query, and a key of the shape of a P-256 public key.
    fn of(entry: &Value) -> Option<Self> {
        let text = entry.get("url")?.as_str()?;
        let url = https_url(text)?;
        if url.path() != NOTIFY_PATH || url.query().is_some() {
            return None;
        }
        let vapid_public_key = p256_key(entry.get("vapid_public_key")?.as_str()?)?;
        Some(Self {
            // As the server wrote it: the homeserver is told the address it announced.
            url: text.to_owned(),
            vapid_public_key,
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// The key to subscribe with, as `pushManager.subscribe` takes it.
    pub fn vapid_public_key(&self) -> &[u8; KEY_LEN] {
        &self.vapid_public_key
    }

    /// A gateway the tests run on this machine (plain http).
    #[cfg(test)]
    pub(crate) fn for_test(url: &str, vapid_public_key: &str) -> Self {
        Self {
            url: url.to_owned(),
            vapid_public_key: p256_key(vapid_public_key).expect("a P-256 key"),
        }
    }
}

/// What the account's server says about push for this app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Offer {
    /// It announces a gateway that can be used.
    Offered(Gateway),
    /// It announces none: no such entry, or no `/.well-known/matrix/client` at all.
    NotOffered,
    /// It announces one that cannot be used: not `https`, another path, a key of the
    /// wrong shape, a file too large.
    Unusable,
    /// The server could not be asked: no answer, or an error of its own.
    Unreachable,
}

impl Offer {
    /// What the server's `/.well-known/matrix/client` says. A file that is not a JSON
    /// object names no gateway.
    pub fn read(body: &[u8]) -> Self {
        if body.len() > MAX_WELL_KNOWN {
            return Self::Unusable;
        }
        let Ok(Value::Object(file)) = serde_json::from_slice::<Value>(body) else {
            return Self::NotOffered;
        };
        match file.get(WELL_KNOWN_KEY) {
            None => Self::NotOffered,
            Some(entry) => Gateway::of(entry).map_or(Self::Unusable, Self::Offered),
        }
    }
}

/// A browser's push subscription, as `PushSubscription.toJSON()` gives it, checked: an
/// `https` endpoint, a P-256 `p256dh` key and a 16-byte `auth` secret. The keys are kept
/// as unpadded base64url, the form the pusher and the gateway use.
#[derive(Clone, PartialEq, Eq)]
pub struct Subscription {
    endpoint: String,
    p256dh: String,
    auth: String,
}

/// Hand-written: the endpoint names the browser at its push service, and the keys are
/// its secrets.
impl fmt::Debug for Subscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Subscription")
    }
}

impl Subscription {
    /// The subscription in `json`, if it is one that can be used.
    pub fn read(json: &str) -> Option<Self> {
        #[derive(Deserialize)]
        struct Keys {
            p256dh: String,
            auth: String,
        }
        #[derive(Deserialize)]
        struct Given {
            endpoint: String,
            keys: Keys,
        }
        if json.len() > MAX_SUBSCRIPTION {
            return None;
        }
        let given: Given = serde_json::from_str(json).ok()?;
        https_url(&given.endpoint)?;
        let p256dh = p256_key(&given.keys.p256dh)?;
        let auth: [u8; AUTH_LEN] = decode(&given.keys.auth, AUTH_LEN)?.try_into().ok()?;
        Some(Self {
            // As the browser gave it: the push service knows it so.
            endpoint: given.endpoint,
            p256dh: URL_SAFE_NO_PAD.encode(p256dh),
            auth: URL_SAFE_NO_PAD.encode(auth),
        })
    }

    /// The pusher's key: the subscription's `p256dh`.
    pub fn pushkey(&self) -> &str {
        &self.p256dh
    }

    /// What the pusher's data holds for the gateway.
    pub fn web_push_data(&self) -> WebPushData {
        WebPushData {
            endpoint: self.endpoint.clone(),
            auth: self.auth.clone(),
        }
    }

    /// A subscription at a push service the tests run on this machine (plain http).
    #[cfg(test)]
    pub(crate) fn for_test(endpoint: &str, p256dh: &str, auth: &str) -> Self {
        Self {
            endpoint: endpoint.to_owned(),
            p256dh: p256dh.to_owned(),
            auth: auth.to_owned(),
        }
    }
}

/// The pusher that has the user's homeserver hand this browser's notifications to
/// `gateway`. Pushers are kept per account and device by the server; one of another
/// account with the same key (the browser's subscription) is replaced.
pub fn pusher(gateway: &Gateway, subscription: &Subscription, lang: &str) -> Pusher {
    let data = subscription.web_push_data();
    let mut http = HttpPusherData::new(gateway.url.clone());
    http.data = Map::from_iter([
        ("endpoint".to_owned(), Value::String(data.endpoint)),
        ("auth".to_owned(), Value::String(data.auth)),
    ]);
    PusherInit {
        ids: pusher_ids(subscription.pushkey()),
        kind: PusherKind::Http(http),
        app_display_name: APP_DISPLAY_NAME.to_owned(),
        device_display_name: DEVICE_DISPLAY_NAME.to_owned(),
        profile_tag: None,
        lang: lang_tag(lang),
    }
    .into()
}

/// Which pusher of this app: the one with this key.
pub fn pusher_ids(pushkey: &str) -> PusherIds {
    PusherIds::new(pushkey.to_owned(), APP_ID.to_owned())
}

/// The browser's language as a pusher takes it (`en`, `de-AT`): a tag of letters,
/// digits and hyphens, else `en`.
pub fn lang_tag(tag: &str) -> String {
    let fine = tag.len() <= MAX_LANG
        && tag.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && tag.split('-').all(|part| {
            (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        });
    if fine {
        tag.to_owned()
    } else {
        "en".to_owned()
    }
}

/// Whether this browser can get pushes while the app is closed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Support {
    /// It has the Push API, notifications and a service worker.
    Supported,
    /// It has not (or this is the terminal).
    #[default]
    Missing,
    /// iOS 16.4 or later in Safari: only the app on the Home Screen gets pushes.
    IosNotInstalled,
    /// iOS before 16.4: no Web Push at all.
    IosTooOld,
}

impl Support {
    /// Why pushes cannot come here, for the setting's hint; `None` where they can.
    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::Supported => None,
            Self::Missing => Some("This browser cannot get notifications while it is closed."),
            Self::IosNotInstalled => Some(
                "On iPhone and iPad only the app on the Home Screen gets these (iOS 16.4 or later): Share, Add to Home Screen.",
            ),
            Self::IosTooOld => {
                Some("These need iOS 16.4 or later, with the app on the Home Screen.")
            }
        }
    }
}

/// Why the browser did not subscribe, as the shell tells the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscribeFailure {
    /// Notifications are not allowed: the user said no, or they are blocked.
    NotAllowed,
    /// No service worker to subscribe with (it failed to register, or took too long).
    NoWorker,
    /// The browser or its push service refused, or could not be reached.
    Refused,
    /// What the browser gave back is not a subscription that can be used.
    Unreadable,
}

impl SubscribeFailure {
    pub fn text(self) -> &'static str {
        match self {
            Self::NotAllowed => "Notifications are not allowed for this site",
            Self::NoWorker => {
                "The app's service worker is not running; reload the page and try again"
            }
            Self::Refused => "The browser could not subscribe for notifications; try again later",
            Self::Unreadable => "The browser's subscription could not be used",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pusher's data and the payload as both halves read and write them; the
    /// gateway reads the data the homeserver passes on, which may hold more.
    #[test]
    fn the_pusher_data_and_the_payload_have_the_shape_both_halves_agree_on() {
        let data = WebPushData {
            endpoint: "https://fcm.googleapis.com/fcm/send/abc".into(),
            auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
        };
        let json = serde_json::to_value(&data).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "endpoint": "https://fcm.googleapis.com/fcm/send/abc",
                "auth": "BTBZMqHH6r4Tts7J_aSIgg",
            })
        );
        // What the homeserver passes on: the pusher's data, here with its format and a
        // field of another app.
        let passed_on = serde_json::json!({
            "endpoint": "https://fcm.googleapis.com/fcm/send/abc",
            "auth": "BTBZMqHH6r4Tts7J_aSIgg",
            "format": "full",
            "org.example.other": true,
        });
        assert_eq!(
            serde_json::from_value::<WebPushData>(passed_on).unwrap(),
            data
        );

        let payload = Payload {
            room_id: Some("!room:example.org".into()),
            event_id: Some("$event".into()),
            room_name: None,
            sender_display_name: Some("Ann".into()),
            unread: 3,
        };
        assert_eq!(
            serde_json::to_string(&payload).unwrap(),
            r#"{"room_id":"!room:example.org","event_id":"$event","sender_display_name":"Ann","unread":3}"#
        );
        assert_eq!(
            serde_json::from_str::<Payload>(r#"{"unread":0}"#).unwrap(),
            Payload::default()
        );

        // Nothing of either in debug output.
        let shown = format!("{data:?} {payload:?}");
        for private in ["fcm", "abc", "BTBZ", "!room", "example", "$event", "Ann"] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
    }

    /// A VAPID public key as the gateway prints it (unpadded base64url of 65 bytes).
    fn vapid_key() -> (String, [u8; KEY_LEN]) {
        let mut key = [7u8; KEY_LEN];
        key[0] = 0x04;
        (URL_SAFE_NO_PAD.encode(key), key)
    }

    fn well_known(entry: Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "m.homeserver": { "base_url": "https://matrix.example.org" },
            WELL_KNOWN_KEY: entry,
        }))
        .unwrap()
    }

    #[test]
    fn a_server_that_announces_a_gateway_offers_it_with_its_address_and_key() {
        let (text, key) = vapid_key();
        let url = "https://matrix.example.org/_matrix/push/v1/notify";
        let offer = Offer::read(&well_known(serde_json::json!({
            "url": url,
            "vapid_public_key": text,
            "org.example.more": 1,
        })));
        let Offer::Offered(gateway) = offer else {
            panic!("{offer:?}");
        };
        assert_eq!(gateway.url(), url);
        assert_eq!(gateway.vapid_public_key(), &key);
        // Padded base64url is the same key; a port is fine.
        let padded = format!("{text}=");
        let offer = Offer::read(&well_known(serde_json::json!({
            "url": "https://example.org:8448/_matrix/push/v1/notify",
            "vapid_public_key": padded,
        })));
        assert!(matches!(&offer, Offer::Offered(g) if g.vapid_public_key() == &key));
    }

    #[test]
    fn a_server_without_the_entry_or_without_the_file_offers_no_push() {
        let bodies: [&[u8]; 6] = [
            br#"{"m.homeserver": {"base_url": "https://matrix.example.org"}}"#,
            b"{}",
            b"[]",
            b"null",
            b"<html><body>Not found</body></html>",
            b"",
        ];
        for body in bodies {
            assert_eq!(
                Offer::read(body),
                Offer::NotOffered,
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn an_announcement_that_cannot_be_used_is_told_from_none() {
        let (key, _) = vapid_key();
        let good_url = "https://example.org/_matrix/push/v1/notify";
        let mut compressed = [7u8; 33];
        compressed[0] = 0x02;
        let unusable = [
            serde_json::json!({ "url": "http://example.org/_matrix/push/v1/notify", "vapid_public_key": key }),
            serde_json::json!({ "url": "https://example.org/_matrix/push/v1/other", "vapid_public_key": key }),
            serde_json::json!({ "url": "https://example.org/_matrix/push/v1/notify/", "vapid_public_key": key }),
            serde_json::json!({ "url": "https://example.org/_matrix/push/v1/notify?x=1", "vapid_public_key": key }),
            serde_json::json!({ "url": "https://example.org/_matrix/push/v1/notify#x", "vapid_public_key": key }),
            serde_json::json!({ "url": "https://user:pass@example.org/_matrix/push/v1/notify", "vapid_public_key": key }),
            serde_json::json!({ "url": "/_matrix/push/v1/notify", "vapid_public_key": key }),
            serde_json::json!({ "url": format!("https://{}.org/_matrix/push/v1/notify", "a".repeat(MAX_URL)), "vapid_public_key": key }),
            serde_json::json!({ "url": 1, "vapid_public_key": key }),
            serde_json::json!({ "vapid_public_key": key }),
            serde_json::json!({ "url": good_url }),
            serde_json::json!({ "url": good_url, "vapid_public_key": URL_SAFE_NO_PAD.encode(compressed) }),
            serde_json::json!({ "url": good_url, "vapid_public_key": URL_SAFE_NO_PAD.encode([4u8; 64]) }),
            serde_json::json!({ "url": good_url, "vapid_public_key": URL_SAFE_NO_PAD.encode([4u8; 66]) }),
            serde_json::json!({ "url": good_url, "vapid_public_key": "not base64!" }),
            serde_json::json!({ "url": good_url, "vapid_public_key": "A".repeat(10_000) }),
            serde_json::json!("https://example.org/_matrix/push/v1/notify"),
            serde_json::json!(null),
        ];
        for entry in unusable {
            let shown = entry.to_string();
            assert_eq!(Offer::read(&well_known(entry)), Offer::Unusable, "{shown}");
        }
        // A file larger than any server's is not read at all.
        let mut large = well_known(serde_json::json!({ "url": good_url, "vapid_public_key": key }));
        large.extend(std::iter::repeat_n(b' ', MAX_WELL_KNOWN));
        assert_eq!(Offer::read(&large), Offer::Unusable);
    }

    fn subscription_json(endpoint: &str, p256dh: &str, auth: &str) -> String {
        serde_json::json!({
            "endpoint": endpoint,
            "expirationTime": null,
            "keys": { "p256dh": p256dh, "auth": auth },
        })
        .to_string()
    }

    #[test]
    fn the_browsers_subscription_is_read_checked_and_its_keys_kept_unpadded() {
        let (p256dh, _) = vapid_key();
        let auth = URL_SAFE_NO_PAD.encode([9u8; AUTH_LEN]);
        let endpoint = "https://fcm.googleapis.com/fcm/send/abc:def";
        let read = Subscription::read(&subscription_json(
            endpoint,
            &format!("{p256dh}="),
            &format!("{auth}=="),
        ))
        .unwrap();
        assert_eq!(read.pushkey(), p256dh);
        assert_eq!(
            read.web_push_data(),
            WebPushData {
                endpoint: endpoint.to_owned(),
                auth: auth.clone(),
            }
        );

        let wrong = [
            (
                "http://fcm.googleapis.com/fcm/send/abc".to_owned(),
                p256dh.clone(),
                auth.clone(),
            ),
            (
                "fcm.googleapis.com/fcm/send/abc".to_owned(),
                p256dh.clone(),
                auth.clone(),
            ),
            (
                endpoint.to_owned(),
                URL_SAFE_NO_PAD.encode([4u8; 64]),
                auth.clone(),
            ),
            (
                endpoint.to_owned(),
                p256dh.clone(),
                URL_SAFE_NO_PAD.encode([9u8; 15]),
            ),
            (
                endpoint.to_owned(),
                p256dh.clone(),
                URL_SAFE_NO_PAD.encode([9u8; 17]),
            ),
            (endpoint.to_owned(), p256dh.clone(), "!!".to_owned()),
        ];
        for (endpoint, p256dh, auth) in wrong {
            assert!(
                Subscription::read(&subscription_json(&endpoint, &p256dh, &auth)).is_none(),
                "{endpoint} {p256dh} {auth}"
            );
        }
        assert!(Subscription::read(r#"{"endpoint": "https://fcm.googleapis.com/x"}"#).is_none());
        assert!(Subscription::read("not json").is_none());
        let long = format!(
            "https://fcm.googleapis.com/{}",
            "a".repeat(MAX_SUBSCRIPTION)
        );
        assert!(Subscription::read(&subscription_json(&long, &p256dh, &auth)).is_none());
    }

    #[test]
    fn the_pusher_follows_the_web_push_convention_the_gateway_reads() {
        let (key, _) = vapid_key();
        let auth = URL_SAFE_NO_PAD.encode([9u8; AUTH_LEN]);
        let url = "https://matrix.example.org/_matrix/push/v1/notify";
        let Offer::Offered(gateway) = Offer::read(&well_known(serde_json::json!({
            "url": url,
            "vapid_public_key": key,
        }))) else {
            panic!("not offered");
        };
        let subscription = Subscription::read(&subscription_json(
            "https://fcm.googleapis.com/fcm/send/abc",
            &key,
            &auth,
        ))
        .unwrap();
        let pusher = pusher(&gateway, &subscription, "de-AT");
        assert_eq!(
            serde_json::to_value(&pusher).unwrap(),
            serde_json::json!({
                "pushkey": key,
                "app_id": APP_ID,
                "kind": "http",
                "data": {
                    "url": url,
                    "endpoint": "https://fcm.googleapis.com/fcm/send/abc",
                    "auth": auth,
                },
                "app_display_name": "matrix-rat",
                "device_display_name": "matrix-rat web",
                "lang": "de-AT",
            })
        );
        // The data the homeserver passes on (all but `url`) is what the gateway reads.
        let mut passed_on = serde_json::to_value(&pusher).unwrap()["data"].clone();
        passed_on.as_object_mut().unwrap().remove("url");
        assert_eq!(
            serde_json::from_value::<WebPushData>(passed_on).unwrap(),
            subscription.web_push_data()
        );
        let ids = serde_json::to_value(pusher_ids(subscription.pushkey())).unwrap();
        assert_eq!(ids, serde_json::json!({ "pushkey": key, "app_id": APP_ID }));
    }

    #[test]
    fn the_language_is_a_tag_or_english() {
        for fine in ["en", "de-AT", "zh-Hant-TW", "sr-Latn"] {
            assert_eq!(lang_tag(fine), fine);
        }
        for wrong in [
            "",
            "en_US",
            "de-",
            "-de",
            "1de",
            "de AT",
            "abcdefghi",
            "x\u{0}",
        ] {
            assert_eq!(lang_tag(wrong), "en", "{wrong:?}");
        }
        assert_eq!(lang_tag(&"ab-".repeat(20)), "en");
    }

    #[test]
    fn gateways_subscriptions_and_offers_print_nothing_private() {
        let (key, _) = vapid_key();
        let auth = URL_SAFE_NO_PAD.encode([9u8; AUTH_LEN]);
        let offer = Offer::read(&well_known(serde_json::json!({
            "url": "https://matrix.example.org/_matrix/push/v1/notify",
            "vapid_public_key": key,
        })));
        let subscription = Subscription::read(&subscription_json(
            "https://fcm.googleapis.com/fcm/send/abc",
            &key,
            &auth,
        ))
        .unwrap();
        let shown = format!("{offer:?} {subscription:?}");
        for private in ["example", "matrix", "fcm", "abc", &key[..12], &auth[..8]] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
    }

    #[test]
    fn every_reason_says_why_and_supported_browsers_have_none() {
        assert_eq!(Support::Supported.reason(), None);
        for support in [
            Support::Missing,
            Support::IosNotInstalled,
            Support::IosTooOld,
        ] {
            assert!(support.reason().is_some_and(|why| !why.is_empty()));
        }
        assert!(Support::IosNotInstalled.reason().unwrap().contains("16.4"));
        assert!(
            Support::IosNotInstalled
                .reason()
                .unwrap()
                .contains("Home Screen")
        );
        for failure in [
            SubscribeFailure::NotAllowed,
            SubscribeFailure::NoWorker,
            SubscribeFailure::Refused,
            SubscribeFailure::Unreadable,
        ] {
            assert!(!failure.text().is_empty());
        }
    }
}
