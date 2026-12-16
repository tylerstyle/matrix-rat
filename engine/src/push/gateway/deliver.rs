//! A message on its way to a browser: whose subscription it is for, whether its push
//! service is one the gateway sends to, and what that service answered.
//!
//! Only the push services of the browsers are reached: Apple's, Google's, Mozilla's and
//! Microsoft's, over `https` on the standard port. A pusher that names anything else is
//! refused for good (its pushkey goes back as `rejected`, and the homeserver removes
//! it): the gateway is no way to make a server send requests elsewhere.

use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use matrix_sdk::reqwest::{self, StatusCode, header};
use p256::PublicKey;
use sha2::{Digest, Sha256};
use url::{Host, Url};

use super::b64;
use super::ece::{self, AUTH_LEN, KEY_LEN};
use super::vapid::VapidKey;
use crate::logsafe;
use crate::push::{APP_ID, WebPushData};

/// The longest endpoint taken. The push services' are a few hundred bytes.
const MAX_ENDPOINT: usize = 2048;

/// A pushkey is at most 512 bytes (the spec's limit on a pusher).
const MAX_PUSHKEY: usize = 512;

/// How long a push service keeps a message for a browser that is offline: a day. A
/// notification older than that is no news.
const TTL: &str = "86400";

/// How much of a push service's answer is read. Only its status counts; the rest is
/// read (up to this) so that the connection can be used again.
pub const MAX_ANSWER: usize = 4096;

/// How long a connection to a push service may take, and a whole message with its
/// answer.
pub const CONNECT_TIME: Duration = Duration::from_secs(5);
pub const SEND_TIME: Duration = Duration::from_secs(10);

/// The push services the gateway sends to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    /// `*.push.apple.com` (`web.push.apple.com` today): Safari, and every browser on
    /// iOS.
    Apple,
    /// `fcm.googleapis.com`: Chrome, and the browsers built on it.
    Google,
    /// `updates.push.services.mozilla.com`: Firefox.
    Mozilla,
    /// `*.notify.windows.com`: Edge on Windows.
    Microsoft,
    /// The tests' own push service on this machine.
    #[cfg(test)]
    Local,
}

impl Service {
    /// The service's name for the log: which family of browsers, nothing more.
    pub fn name(self) -> &'static str {
        match self {
            Self::Apple => "apple",
            Self::Google => "google",
            Self::Mozilla => "mozilla",
            Self::Microsoft => "microsoft",
            #[cfg(test)]
            Self::Local => "local",
        }
    }
}

/// Which endpoints the gateway sends to. Outside the tests: the push services alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Allowlist {
    PushServices,
    /// `http://127.0.0.1` on this port: the tests' fake push service. There is no way
    /// to this outside the tests.
    #[cfg(test)]
    Local(u16),
}

impl Allowlist {
    /// The endpoint, if the gateway may send to it, and whose it is.
    pub fn check(self, endpoint: &str) -> Option<(Url, Service)> {
        if endpoint.len() > MAX_ENDPOINT {
            return None;
        }
        let url = Url::parse(endpoint).ok()?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return None;
        }
        let service = match self {
            Self::PushServices => {
                // `port()` is `None` for the scheme's own port, also when it is written.
                if url.scheme() != "https" || url.port().is_some() {
                    return None;
                }
                let Some(Host::Domain(host)) = url.host() else {
                    return None;
                };
                // Apple's endpoints may be on any subdomain of `push.apple.com`, as
                // WebKit tells servers that allow endpoints by name; Microsoft's are on
                // subdomains of `notify.windows.com`. The bare names are no endpoint's
                // (`web.push.apple.com` and `*.notify.windows.com` are), so they are not
                // taken: a wildcard stands for a subdomain.
                match host {
                    "fcm.googleapis.com" => Service::Google,
                    "updates.push.services.mozilla.com" => Service::Mozilla,
                    host if is_subdomain(host, ".push.apple.com") => Service::Apple,
                    host if is_subdomain(host, ".notify.windows.com") => Service::Microsoft,
                    _ => return None,
                }
            }
            #[cfg(test)]
            Self::Local(port) => {
                if url.scheme() != "http"
                    || url.host() != Some(Host::Ipv4(std::net::Ipv4Addr::LOCALHOST))
                    || url.port() != Some(port)
                {
                    return None;
                }
                Service::Local
            }
        };
        Some((url, service))
    }

    /// Whether the client may speak plain `http` (only to the tests' push service).
    pub fn https_only(self) -> bool {
        match self {
            Self::PushServices => true,
            #[cfg(test)]
            Self::Local(_) => false,
        }
    }
}

/// Whether `host` is a subdomain of `suffix` (given with its leading dot): one or more
/// labels in front of it, each a DNS name's label. The URL parser takes more than DNS
/// does (`a!b`, `_`), so the labels are checked here.
fn is_subdomain(host: &str, suffix: &str) -> bool {
    host.len() <= 253
        && host
            .strip_suffix(suffix)
            .is_some_and(|labels| !labels.is_empty() && labels.split('.').all(is_dns_label))
}

/// A DNS label: 1 to 63 letters, digits and `-`, neither first nor last a `-`.
fn is_dns_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-')
}

/// Why a pusher can never be served: its pushkey goes back as `rejected`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unusable {
    /// A pusher of another app.
    OtherApp,
    /// The pushkey is not a public key of P-256, uncompressed, in base64url.
    BadKey,
    /// The pusher's data has no endpoint and secret (strings).
    NoData,
    /// The `auth` secret is not 16 bytes in base64url.
    BadAuth,
    /// The endpoint is not one of the push services', over `https`.
    NotAllowed,
}

impl Unusable {
    pub fn name(self) -> &'static str {
        match self {
            Self::OtherApp => "other app",
            Self::BadKey => "bad key",
            Self::NoData => "no endpoint",
            Self::BadAuth => "bad secret",
            Self::NotAllowed => "endpoint not allowed",
        }
    }
}

/// A browser's subscription, as its pusher gave it: where messages go, and the keys
/// to encrypt them for.
pub struct Subscription {
    endpoint: Url,
    service: Service,
    receiver: PublicKey,
    receiver_bytes: [u8; KEY_LEN],
    auth: [u8; AUTH_LEN],
}

/// Hand-written: the endpoint and the keys are the browser's.
impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription")
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

impl Subscription {
    /// The subscription of a device the homeserver named, if the gateway can serve it.
    pub fn of(
        app_id: &str,
        pushkey: &str,
        data: Option<serde_json::Value>,
        allow: Allowlist,
    ) -> Result<Self, Unusable> {
        if app_id != APP_ID {
            return Err(Unusable::OtherApp);
        }
        if pushkey.len() > MAX_PUSHKEY {
            return Err(Unusable::BadKey);
        }
        let receiver_bytes: [u8; KEY_LEN] = b64::decode(pushkey, KEY_LEN)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(Unusable::BadKey)?;
        // The uncompressed form only: it is what the key derivation takes as given.
        if receiver_bytes[0] != 4 {
            return Err(Unusable::BadKey);
        }
        let receiver = PublicKey::from_sec1_bytes(&receiver_bytes).map_err(|_| Unusable::BadKey)?;
        let data: WebPushData = data
            .and_then(|data| serde_json::from_value(data).ok())
            .ok_or(Unusable::NoData)?;
        let auth: [u8; AUTH_LEN] = b64::decode(&data.auth, AUTH_LEN)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(Unusable::BadAuth)?;
        let (endpoint, service) = allow.check(&data.endpoint).ok_or(Unusable::NotAllowed)?;
        Ok(Self {
            endpoint,
            service,
            receiver,
            receiver_bytes,
            auth,
        })
    }

    pub fn service(&self) -> Service {
        self.service
    }

    /// The `Topic` of a message about `room_id`: a newer message with the same topic
    /// takes the place of one the push service still holds, so a browser that was
    /// offline gets one message per room. Hashed with the subscription's secret, so that
    /// the push service cannot tell that two subscriptions get messages about the same
    /// room. 22 characters of base64url (RFC 8030 allows 32).
    pub fn topic(&self, room_id: &str) -> String {
        let digest = Sha256::new()
            .chain_update(b"matrix-rat push topic\0")
            .chain_update(self.auth)
            .chain_update(room_id.as_bytes())
            .finalize();
        URL_SAFE_NO_PAD.encode(&digest[..16])
    }
}

/// What came of a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The push service took it.
    Delivered,
    /// The push service knows the subscription no more (404 or 410): the pusher goes.
    Gone,
    /// It did not get through this time: counted and logged, the pusher stays.
    Failed,
    /// It did not get through, and trying once more soon may help: the push service
    /// was busy or failed (429, 5xx), or could not be reached. With the pause it asked
    /// for (`Retry-After` in seconds), if it named one.
    Busy(Option<Duration>),
}

/// What goes into one message: the payload (JSON, not yet encrypted), its topic, and
/// whether it is urgent.
pub struct Message<'a> {
    pub payload: &'a [u8],
    pub topic: Option<String>,
    pub urgent: bool,
}

/// Encrypts `message` for `subscription`, signs a token for its push service and sends
/// it. Each failure is logged by its kind and the service's name.
pub async fn send(
    http: &reqwest::Client,
    key: &VapidKey,
    subject: &str,
    subscription: &Subscription,
    message: &Message<'_>,
) -> Outcome {
    let service = subscription.service.name();
    let body = match ece::encrypt(
        message.payload,
        &subscription.receiver,
        &subscription.receiver_bytes,
        &subscription.auth,
    ) {
        Ok(body) => body,
        Err(err) => {
            tracing::warn!(service, why = %err, "push gateway: could not encrypt");
            return Outcome::Failed;
        }
    };
    let audience = subscription.endpoint.origin().ascii_serialization();
    let authorization = match key.authorization(&audience, subject, SystemTime::now()) {
        Ok(authorization) => authorization,
        Err(_) => {
            tracing::warn!(service, "push gateway: could not sign the token");
            return Outcome::Failed;
        }
    };
    let mut request = http
        .post(subscription.endpoint.clone())
        .header(header::CONTENT_ENCODING, "aes128gcm")
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header("TTL", TTL)
        .header("Urgency", if message.urgent { "high" } else { "normal" })
        .header(header::AUTHORIZATION, authorization)
        .body(body);
    if let Some(topic) = &message.topic {
        request = request.header("Topic", topic.as_str());
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(err) => {
            tracing::warn!(service, why = %logsafe::kind(&err), "push gateway: no answer from the push service");
            // Not reached, it has nothing: worth another try. One that took the
            // message and did not answer in time may show it, and a second try
            // would show it twice.
            return if err.is_connect() {
                Outcome::Busy(None)
            } else {
                Outcome::Failed
            };
        }
    };
    let status = response.status();
    let wait = retry_after(response.headers());
    drain(response).await;
    let outcome = match outcome(status) {
        Outcome::Busy(_) => Outcome::Busy(wait),
        outcome @ (Outcome::Delivered | Outcome::Gone | Outcome::Failed) => outcome,
    };
    if matches!(outcome, Outcome::Failed | Outcome::Busy(_)) {
        tracing::warn!(
            service,
            status = status.as_u16(),
            "push gateway: the push service refused"
        );
    }
    outcome
}

/// The pause an answer asks for before the next try: `Retry-After` in seconds. One
/// that is there and is not a number of seconds that can be counted (a date, a number
/// beyond any clock, anything else) asks for an unknown pause: taken for longer than
/// any retry waits, so that the push service is not asked again too soon.
pub fn retry_after(headers: &header::HeaderMap) -> Option<Duration> {
    let asked = headers.get(header::RETRY_AFTER)?;
    let seconds = asked.to_str().ok().map(str::trim);
    Some(
        seconds
            .and_then(|seconds| seconds.parse::<u64>().ok())
            .map_or(Duration::MAX, Duration::from_secs),
    )
}

/// What an answer of a push service means for the pusher. A redirect is not followed
/// (and counts as a failure): the endpoint is the subscription's, nowhere else.
///
/// Only 404 and 410 say that the subscription is gone. 401 and 403 say that the push
/// service does not take the gateway's token, which is the gateway's fault, not the
/// subscription's (a wrong or new key file, a clock that is off): were they `rejected`,
/// one wrong key file would have the homeserver delete every user's pusher at once.
/// They count as failures, and the pushers stay until the key is right again (the
/// browser app registers its pusher anew on each start in any case).
///
/// A busy push service (429) and one that failed (5xx) may take the message when
/// asked again (`Busy`).
pub fn outcome(status: StatusCode) -> Outcome {
    if status.is_success() {
        Outcome::Delivered
    } else if matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        Outcome::Gone
    } else if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        Outcome::Busy(None)
    } else {
        Outcome::Failed
    }
}

/// Reads what is left of an answer, up to [`MAX_ANSWER`], and drops it. Once that much
/// is read it stops, without waiting for more.
async fn drain(mut response: reqwest::Response) {
    let mut read = 0usize;
    while read < MAX_ANSWER {
        match response.chunk().await {
            Ok(Some(chunk)) => read = read.saturating_add(chunk.len()),
            Ok(None) | Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use p256::SecretKey;
    use p256::elliptic_curve::Generate;
    use p256::elliptic_curve::sec1::ToSec1Point;

    use super::*;

    #[test]
    fn only_the_known_push_services_are_sent_to() {
        let allow = Allowlist::PushServices;
        for (endpoint, service) in [
            ("https://web.push.apple.com/QGuQyavXutnMH", Service::Apple),
            (
                "https://fcm.googleapis.com/fcm/send/abc:def",
                Service::Google,
            ),
            ("https://fcm.googleapis.com/wp/abc", Service::Google),
            ("https://FCM.googleapis.com:443/wp/abc", Service::Google),
            (
                "https://updates.push.services.mozilla.com/wpush/v2/gAAAA",
                Service::Mozilla,
            ),
            (
                "https://wns2-par02p.notify.windows.com/w/?token=BQYAAA",
                Service::Microsoft,
            ),
            ("https://db5p.wns.notify.windows.com/w/", Service::Microsoft),
            ("https://web.push.apple.com/abc", Service::Apple),
            ("https://api.push.apple.com/abc", Service::Apple),
            ("https://eu-1.web.push.apple.com/abc", Service::Apple),
            ("https://WEB.Push.Apple.com/abc", Service::Apple),
            (
                "https://xn--bcher-kva.notify.windows.com/w/",
                Service::Microsoft,
            ),
        ] {
            let (url, found) = allow
                .check(endpoint)
                .unwrap_or_else(|| panic!("{endpoint}"));
            assert_eq!(found, service, "{endpoint}");
            assert_eq!(url.scheme(), "https");
        }
        let long = format!("https://fcm.googleapis.com/{}", "a".repeat(MAX_ENDPOINT));
        let long_label = format!("https://{}.push.apple.com/abc", "a".repeat(64));
        let longest_label = format!("https://{}.push.apple.com/abc", "a".repeat(63));
        assert!(allow.check(&longest_label).is_some());
        let long_host = format!("https://{}push.apple.com/abc", "abcdefgh.".repeat(28));
        for endpoint in [
            "http://fcm.googleapis.com/wp/abc",
            "https://fcm.googleapis.com:8443/wp/abc",
            "https://user:pass@fcm.googleapis.com/wp/abc",
            "https://user@fcm.googleapis.com/wp/abc",
            "https://fcm.googleapis.com/wp/abc#x",
            "https://fcm.googleapis.com.example.org/wp/abc",
            "https://evilfcm.googleapis.com/wp/abc",
            "https://googleapis.com/wp/abc",
            "https://notify.windows.com/w/",
            "https://.notify.windows.com/w/",
            "https://x.notify.windows.com.example.org/w/",
            "https://notify-windows.com/w/",
            "https://push.apple.com/abc",
            "https://.push.apple.com/abc",
            "https://apple.com/abc",
            "https://webpush.apple.com/abc",
            "https://web.push.apple.com.example.org/abc",
            "https://a!b.notify.windows.com/w/",
            "https://a_b.notify.windows.com/w/",
            "https://-bad.notify.windows.com/w/",
            "https://bad-.notify.windows.com/w/",
            "https://x..notify.windows.com/w/",
            "https://a$b.push.apple.com/abc",
            "https://a_b.push.apple.com/abc",
            "https://-web.push.apple.com/abc",
            long_label.as_str(),
            long_host.as_str(),
            "https://push.example.org/wp/abc",
            "https://127.0.0.1/wp/abc",
            "https://[::1]/wp/abc",
            "https://192.0.2.10/wp/abc",
            "http://127.0.0.1:8080/ok",
            "https://localhost/wp/abc",
            "ftp://fcm.googleapis.com/wp/abc",
            "fcm.googleapis.com/wp/abc",
            "",
            long.as_str(),
        ] {
            assert_eq!(allow.check(endpoint), None, "{endpoint}");
        }
        assert!(allow.https_only());
        // The tests' own push service is one address on this machine, nothing else.
        let local = Allowlist::Local(4242);
        assert!(local.check("http://127.0.0.1:4242/ok/1").is_some());
        assert_eq!(local.check("http://127.0.0.1:4243/ok/1"), None);
        assert_eq!(local.check("http://localhost:4242/ok/1"), None);
        assert_eq!(local.check("https://fcm.googleapis.com/wp/abc"), None);
    }

    fn browser() -> (SecretKey, String) {
        let secret = SecretKey::try_generate().unwrap();
        let public = URL_SAFE_NO_PAD.encode(secret.public_key().to_sec1_point(false).as_bytes());
        (secret, public)
    }

    fn data(endpoint: &str, auth: &str) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "endpoint": endpoint, "auth": auth }))
    }

    #[test]
    fn a_pusher_the_gateway_cannot_serve_is_unusable_for_good() {
        let (_, pushkey) = browser();
        let endpoint = "https://fcm.googleapis.com/wp/abc";
        let auth = URL_SAFE_NO_PAD.encode([9u8; 16]);
        let allow = Allowlist::PushServices;
        let usable = Subscription::of(APP_ID, &pushkey, data(endpoint, &auth), allow).unwrap();
        assert_eq!(usable.service(), Service::Google);
        // With padding, as some browsers write base64url, it is the same key.
        let padded = format!("{pushkey}=");
        assert!(Subscription::of(APP_ID, &padded, data(endpoint, &auth), allow).is_ok());

        let compressed = {
            let (secret, _) = browser();
            URL_SAFE_NO_PAD.encode(secret.public_key().to_sec1_point(true).as_bytes())
        };
        let mut off_curve = URL_SAFE_NO_PAD.decode(&pushkey).unwrap();
        off_curve[64] ^= 1;
        let off_curve = URL_SAFE_NO_PAD.encode(off_curve);
        let long_key = "A".repeat(600);
        let cases: Vec<(&str, &str, Option<serde_json::Value>, Unusable)> = vec![
            (
                "org.example.app",
                pushkey.as_str(),
                data(endpoint, &auth),
                Unusable::OtherApp,
            ),
            (
                "",
                pushkey.as_str(),
                data(endpoint, &auth),
                Unusable::OtherApp,
            ),
            (APP_ID, "", data(endpoint, &auth), Unusable::BadKey),
            (
                APP_ID,
                "not base64!",
                data(endpoint, &auth),
                Unusable::BadKey,
            ),
            (
                APP_ID,
                compressed.as_str(),
                data(endpoint, &auth),
                Unusable::BadKey,
            ),
            (
                APP_ID,
                off_curve.as_str(),
                data(endpoint, &auth),
                Unusable::BadKey,
            ),
            (
                APP_ID,
                long_key.as_str(),
                data(endpoint, &auth),
                Unusable::BadKey,
            ),
            (APP_ID, pushkey.as_str(), None, Unusable::NoData),
            (
                APP_ID,
                pushkey.as_str(),
                Some(serde_json::json!({})),
                Unusable::NoData,
            ),
            (
                APP_ID,
                pushkey.as_str(),
                Some(serde_json::json!({"endpoint": 5, "auth": auth})),
                Unusable::NoData,
            ),
            (
                APP_ID,
                pushkey.as_str(),
                Some(serde_json::json!({"endpoint": endpoint})),
                Unusable::NoData,
            ),
            (
                APP_ID,
                pushkey.as_str(),
                data(endpoint, "short"),
                Unusable::BadAuth,
            ),
            (
                APP_ID,
                pushkey.as_str(),
                data(endpoint, &URL_SAFE_NO_PAD.encode([1u8; 32])),
                Unusable::BadAuth,
            ),
            (
                APP_ID,
                pushkey.as_str(),
                data("https://push.example.org/x", &auth),
                Unusable::NotAllowed,
            ),
            (
                APP_ID,
                pushkey.as_str(),
                data("http://127.0.0.1:8080/x", &auth),
                Unusable::NotAllowed,
            ),
        ];
        // base64url only: the standard alphabet's `+` and `/` are no pushkey's. The key
        // is RFC 8291's receiver key, which has both `-` and `_` to be written as them.
        let fixed = "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
        assert!(fixed.contains('-') && fixed.contains('_'));
        assert!(Subscription::of(APP_ID, fixed, data(endpoint, &auth), allow).is_ok());
        let standard_alphabet = fixed.replace('-', "+").replace('_', "/");
        assert_eq!(
            Subscription::of(APP_ID, &standard_alphabet, data(endpoint, &auth), allow).unwrap_err(),
            Unusable::BadKey
        );
        for (app_id, pushkey, data, why) in cases {
            assert_eq!(
                Subscription::of(app_id, pushkey, data, allow).unwrap_err(),
                why,
                "{app_id} {pushkey}"
            );
        }
        // Nothing of it in debug output.
        let shown = format!("{usable:?}");
        assert!(!shown.contains("fcm") && !shown.contains("abc"), "{shown}");
    }

    /// The topic is short enough for every push service, the same for a room's
    /// messages to one browser, and different for another room or another browser.
    #[test]
    fn the_topic_collapses_one_rooms_messages_to_one_browser() {
        let (_, pushkey) = browser();
        let make = |auth: [u8; 16]| {
            Subscription::of(
                APP_ID,
                &pushkey,
                data(
                    "https://web.push.apple.com/abc",
                    &URL_SAFE_NO_PAD.encode(auth),
                ),
                Allowlist::PushServices,
            )
            .unwrap()
        };
        let one = make([1; 16]);
        let other = make([2; 16]);
        let topic = one.topic("!room:example.org");
        assert_eq!(topic.len(), 22);
        assert!(
            topic
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "{topic}"
        );
        assert_eq!(one.topic("!room:example.org"), topic);
        assert_ne!(one.topic("!other:example.org"), topic);
        assert_ne!(other.topic("!room:example.org"), topic);
        assert!(!topic.contains("room"));
    }

    /// The push service refusing the gateway's token is no reason to delete the
    /// pusher: a wrong key file must not cost every user theirs.
    #[test]
    fn a_refused_token_keeps_the_pusher() {
        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            assert_eq!(outcome(status), Outcome::Failed, "{status}");
        }
    }

    #[test]
    fn a_push_services_answer_says_whether_the_pusher_stays() {
        for status in [200, 201, 202] {
            assert_eq!(
                outcome(StatusCode::from_u16(status).unwrap()),
                Outcome::Delivered
            );
        }
        for status in [404, 410] {
            assert_eq!(
                outcome(StatusCode::from_u16(status).unwrap()),
                Outcome::Gone
            );
        }
        for status in [301, 307, 400, 401, 403, 413] {
            assert_eq!(
                outcome(StatusCode::from_u16(status).unwrap()),
                Outcome::Failed,
                "{status}"
            );
        }
        for status in [429, 500, 502, 503, 504] {
            assert_eq!(
                outcome(StatusCode::from_u16(status).unwrap()),
                Outcome::Busy(None),
                "{status}"
            );
        }
    }

    /// The pause a push service asks for is read in seconds; anything else names none.
    #[test]
    fn the_pause_a_push_service_asks_for_is_read_in_seconds() {
        let asked = |value: &str| {
            let mut headers = header::HeaderMap::new();
            headers.insert(header::RETRY_AFTER, value.parse().unwrap());
            retry_after(&headers)
        };
        assert_eq!(asked("0"), Some(Duration::ZERO));
        assert_eq!(asked("3"), Some(Duration::from_secs(3)));
        assert_eq!(asked(" 120 "), Some(Duration::from_secs(120)));
        // Asked for a pause that cannot be told: longer than any retry waits.
        for unknown in [
            "Wed, 21 Oct 2015 07:28:00 GMT",
            "-1",
            "1.5",
            "99999999999999999999999",
            "",
        ] {
            assert_eq!(asked(unknown), Some(Duration::MAX), "{unknown}");
        }
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::RETRY_AFTER,
            header::HeaderValue::from_bytes(b"\xff").unwrap(),
        );
        assert_eq!(retry_after(&headers), Some(Duration::MAX));
        // Not asked for one: the gateway's own pause.
        assert_eq!(retry_after(&header::HeaderMap::new()), None);
    }
}
