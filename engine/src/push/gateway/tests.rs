//! The gateway between a homeserver and a push service, both played here: the
//! homeserver by a client that posts notifications as Tuwunel does, the push service by
//! a small server on this machine (reachable only through the tests' own allowlist),
//! and the browser by the keys it would hold.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, Uri};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures::StreamExt as _;
use p256::SecretKey;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::elliptic_curve::Generate;
use p256::elliptic_curve::sec1::ToSec1Point;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpSocket, TcpStream};

use super::notify::tests::tuwunel_notify;
use super::*;
use crate::push::{APP_ID, Payload};

const SUBJECT: &str = "mailto:ops@example.org";

/// What the fake push service saw of one message.
#[derive(Clone)]
struct Seen {
    path: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

/// A push service on this machine. It answers by the first part of the path: `ok`
/// takes the message, `gone` and `missing` know the subscription no more (410, 404),
/// `busy` asks to wait (429), `unauthorized` and `forbidden` refuse the gateway's
/// token (401, 403), `broken` fails (500), `moved` points elsewhere (307),
/// `slow` takes it after half a second, `large` answers with a megabyte, `stall`
/// answers with as much as the gateway reads of an answer and then nothing more,
/// `flaky` is unavailable the first time a path is asked (503, try again at once) and
/// takes it the next, `patient` asks to be left alone for half a minute (429), `dated`
/// until a date (503).
struct PushService {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl PushService {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
            let log = Arc::clone(&log);
            async move {
                let path = uri.path().to_owned();
                let asked = {
                    let mut log = log.lock().unwrap();
                    log.push(Seen {
                        path: path.clone(),
                        headers,
                        body: body.to_vec(),
                    });
                    log.iter().filter(|seen| seen.path == path).count()
                };
                let first = path.trim_start_matches('/').split('/').next().unwrap_or("");
                match first {
                    "ok" => StatusCode::CREATED.into_response(),
                    "gone" => StatusCode::GONE.into_response(),
                    "missing" => StatusCode::NOT_FOUND.into_response(),
                    "busy" => StatusCode::TOO_MANY_REQUESTS.into_response(),
                    "unauthorized" => StatusCode::UNAUTHORIZED.into_response(),
                    "forbidden" => StatusCode::FORBIDDEN.into_response(),
                    "broken" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                    "flaky" if asked == 1 => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [(header::RETRY_AFTER, "0")],
                    )
                        .into_response(),
                    "flaky" => StatusCode::CREATED.into_response(),
                    "patient" => (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "30")])
                        .into_response(),
                    "dated" => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [(header::RETRY_AFTER, "Wed, 21 Oct 2037 07:28:00 GMT")],
                    )
                        .into_response(),
                    "moved" => (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, "/ok/elsewhere")],
                    )
                        .into_response(),
                    "slow" => {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        StatusCode::CREATED.into_response()
                    }
                    "large" => (StatusCode::CREATED, vec![b'x'; 1 << 20]).into_response(),
                    "stall" => {
                        let first = futures::stream::once(async {
                            Ok::<_, std::io::Error>(Bytes::from(vec![b'x'; deliver::MAX_ANSWER]))
                        });
                        let body =
                            axum::body::Body::from_stream(first.chain(futures::stream::pending()));
                        (StatusCode::CREATED, body).into_response()
                    }
                    _ => StatusCode::BAD_REQUEST.into_response(),
                }
            }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { port, seen }
    }

    fn endpoint(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}/{path}", self.port)
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

/// A browser's subscription: the keys it keeps, and what its pusher holds.
struct Browser {
    secret: SecretKey,
    pushkey: String,
    auth: [u8; 16],
}

impl Browser {
    fn new() -> Self {
        let secret = SecretKey::try_generate().unwrap();
        let pushkey = URL_SAFE_NO_PAD.encode(secret.public_key().to_sec1_point(false).as_bytes());
        let mut auth = [0u8; 16];
        getrandom::fill(&mut auth).unwrap();
        Self {
            secret,
            pushkey,
            auth,
        }
    }

    /// The device as the homeserver names it in a notification.
    fn device(&self, endpoint: &str) -> Value {
        json!({
            "app_id": APP_ID,
            "pushkey": self.pushkey,
            "pushkey_ts": 1765000000,
            "data": { "endpoint": endpoint, "auth": URL_SAFE_NO_PAD.encode(self.auth) },
            "tweaks": { "sound": "default" }
        })
    }

    fn read(&self, body: &[u8]) -> Payload {
        let plaintext = ece::decrypt(body, &self.secret, &self.auth).expect("readable");
        serde_json::from_slice(&plaintext).unwrap()
    }
}

/// The gateway on a port of this machine, sending only to `allow`.
struct Running {
    url: String,
    base: String,
    public_key: String,
    gateway: Arc<Gateway>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    done: tokio::task::JoinHandle<std::io::Result<()>>,
    client: reqwest::Client,
}

impl Running {
    async fn start(allow: Allowlist) -> Self {
        Self::start_with(allow, Doors::default()).await
    }

    async fn start_with(allow: Allowlist, doors: Doors) -> Self {
        let key = VapidKey::generate().unwrap();
        let public_key = key.public_key().to_owned();
        let gateway = Arc::new(Gateway::new(key, SUBJECT.to_owned(), allow).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let done = tokio::spawn(serve(listener, Arc::clone(&gateway), doors, async move {
            let _ = stopped.await;
        }));
        Self {
            url: format!("{base}{NOTIFY_PATH}"),
            base,
            public_key,
            gateway,
            stop: Some(stop),
            done,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }

    async fn try_post_as(
        &self,
        body: impl Into<reqwest::Body>,
        kind: Option<&str>,
    ) -> reqwest::Result<(u16, Value)> {
        let mut request = self.client.post(&self.url).body(body);
        if let Some(kind) = kind {
            request = request.header(header::CONTENT_TYPE, kind);
        }
        let response = request.send().await?;
        let status = response.status().as_u16();
        let text = response.text().await?;
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }

    async fn post_as(&self, body: impl Into<reqwest::Body>, kind: Option<&str>) -> (u16, Value) {
        self.try_post_as(body, kind).await.unwrap()
    }

    /// A body over the limit is answered with 413 without being read to its end. The
    /// gateway then closes the connection with the rest of the body unread, which the
    /// client may see as a reset before it reads the answer: that counts as refused
    /// too, as long as nothing was sent and the gateway goes on serving.
    async fn post_too_large(&self, body: impl Into<reqwest::Body>) {
        let posted = self.try_post_as(body, Some("application/json"));
        match tokio::time::timeout(READ_TIME, posted).await {
            Ok(Ok((status, answer))) => {
                assert_eq!((status, &answer["errcode"]), (413, &json!("M_TOO_LARGE")));
            }
            Ok(Err(err)) => assert!(!err.is_timeout(), "{err}"),
            Err(_) => panic!("the body was waited for"),
        }
    }

    async fn post(&self, notification: &Value) -> (u16, Value) {
        self.post_as(
            serde_json::to_vec(notification).unwrap(),
            Some("application/json"),
        )
        .await
    }
}

fn rejected(answer: &Value) -> Vec<String> {
    let mut keys: Vec<String> = answer["rejected"]
        .as_array()
        .unwrap_or_else(|| panic!("{answer}"))
        .iter()
        .map(|key| key.as_str().unwrap().to_owned())
        .collect();
    keys.sort();
    keys
}

/// The claims of a VAPID `Authorization` header, after its signature is checked with
/// the gateway's public key.
fn vapid_claims(authorization: &str, public_key: &str) -> Value {
    let (token, key) = authorization
        .strip_prefix("vapid t=")
        .and_then(|rest| rest.split_once(", k="))
        .unwrap_or_else(|| panic!("{authorization}"));
    assert_eq!(key, public_key);
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let verifying = VerifyingKey::from_sec1_bytes(&URL_SAFE_NO_PAD.decode(key).unwrap()).unwrap();
    let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).unwrap();
    verifying
        .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
        .unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap()
}

/// Each answer of a push service, and each pusher the gateway cannot serve, comes back
/// to the homeserver as it should: the pushkeys of pushers that can go are `rejected`,
/// those that failed for now are not. A redirect is not followed, and nothing is sent
/// where the allowlist does not reach.
#[tokio::test]
async fn push_services_answers_map_to_the_rejected_pushkeys() {
    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::Local(service.port)).await;
    let browsers: Vec<Browser> = (0..8).map(|_| Browser::new()).collect();
    let mut other_app = browsers[6].device(&service.endpoint("ok/other"));
    other_app["app_id"] = "org.example.other".into();
    let devices = json!([
        browsers[0].device(&service.endpoint("ok/1")),
        browsers[1].device(&service.endpoint("gone/1")),
        browsers[2].device(&service.endpoint("missing/1")),
        browsers[3].device(&service.endpoint("busy/1")),
        browsers[4].device(&service.endpoint("broken/1")),
        browsers[5].device(&service.endpoint("moved/1")),
        other_app,
        browsers[7].device("https://push.example.org/ok/1"),
    ]);
    let (status, answer) = gateway.post(&tuwunel_notify(devices)).await;
    assert_eq!(status, 200, "{answer}");
    let mut expected = vec![
        browsers[1].pushkey.clone(),
        browsers[2].pushkey.clone(),
        browsers[6].pushkey.clone(),
        browsers[7].pushkey.clone(),
    ];
    expected.sort();
    assert_eq!(rejected(&answer), expected);

    let mut paths: Vec<String> = service.seen().into_iter().map(|seen| seen.path).collect();
    paths.sort();
    // A busy (429) or broken (500) push service is asked twice.
    assert_eq!(
        paths,
        [
            "/broken/1",
            "/broken/1",
            "/busy/1",
            "/busy/1",
            "/gone/1",
            "/missing/1",
            "/moved/1",
            "/ok/1"
        ]
    );

    // A pushkey named twice is rejected once.
    let twice = json!([
        browsers[1].device(&service.endpoint("gone/2")),
        browsers[1].device(&service.endpoint("gone/3")),
    ]);
    let (status, answer) = gateway.post(&tuwunel_notify(twice)).await;
    assert_eq!(status, 200);
    assert_eq!(
        rejected(&answer),
        std::slice::from_ref(&browsers[1].pushkey)
    );
}

/// A push service that is busy for a moment gets the message when it is asked again,
/// after the pause it named; one that asks for a longer pause than a notification has
/// (or one it does not name in seconds) is not asked again; and the second try is
/// the same message.
#[tokio::test]
async fn a_push_service_busy_for_a_moment_is_asked_once_more() {
    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::Local(service.port)).await;
    let browsers: Vec<Browser> = (0..3).map(|_| Browser::new()).collect();
    let devices = json!([
        browsers[0].device(&service.endpoint("flaky/1")),
        browsers[1].device(&service.endpoint("patient/1")),
        browsers[2].device(&service.endpoint("dated/1")),
    ]);
    let began = std::time::Instant::now();
    let (status, answer) = gateway.post(&tuwunel_notify(devices)).await;
    assert_eq!((status, rejected(&answer)), (200, Vec::<String>::new()));
    assert!(began.elapsed() < RETRY_MAX, "{:?}", began.elapsed());
    let seen = service.seen();
    let flaky: Vec<&Seen> = seen.iter().filter(|seen| seen.path == "/flaky/1").collect();
    assert_eq!(flaky.len(), 2);
    assert_eq!(
        browsers[0].read(&flaky[0].body),
        browsers[0].read(&flaky[1].body)
    );
    // Neither a long pause nor one that is not a number of seconds is guessed at.
    for left_alone in ["/patient/1", "/dated/1"] {
        let asked = seen.iter().filter(|seen| seen.path == left_alone).count();
        assert_eq!(asked, 1, "{left_alone}");
    }
}

/// A push service that cannot be reached is worth one more try (nothing was sent);
/// one that took the message and did not answer in time is not (it may show it, and a
/// second try would show it twice).
#[tokio::test]
async fn an_unreachable_push_service_is_worth_a_retry_and_a_late_one_is_not() {
    let key = VapidKey::generate().unwrap();
    let client = |timeout: Duration| {
        let builder = reqwest::Client::builder().no_proxy();
        builder.timeout(timeout).build().unwrap()
    };
    let browser = Browser::new();
    let message = Message {
        payload: b"{}",
        topic: None,
        urgent: false,
    };
    let subscription = |port: u16| {
        let device = browser.device(&format!("http://127.0.0.1:{port}/ok/1"));
        Subscription::of(
            APP_ID,
            device["pushkey"].as_str().unwrap(),
            Some(device["data"].clone()),
            Allowlist::Local(port),
        )
        .unwrap()
    };
    // Nobody listens on this port, and as it is held no other test can begin to. The refusal
    // comes at once; the time is only for a machine that is busy.
    let held = TcpSocket::new_v4().unwrap();
    held.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = held.local_addr().unwrap().port();
    let http = client(Duration::from_secs(20));
    let outcome = deliver::send(&http, &key, SUBJECT, &subscription(port), &message).await;
    assert_eq!(outcome, Outcome::Busy(None));
    drop(held);
    // This one takes the connection and the message and never answers.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let http = client(Duration::from_millis(300));
    let outcome = deliver::send(&http, &key, SUBJECT, &subscription(port), &message).await;
    assert_eq!(outcome, Outcome::Failed);
    drop(silent);
}

/// A push service that refuses the gateway's token (a wrong key file) costs nobody
/// their pusher: nothing is `rejected`, whatever the number of devices.
#[tokio::test]
async fn a_refused_token_rejects_no_pusher() {
    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::Local(service.port)).await;
    let browsers: Vec<Browser> = (0..4).map(|_| Browser::new()).collect();
    let devices = json!([
        browsers[0].device(&service.endpoint("unauthorized/1")),
        browsers[1].device(&service.endpoint("forbidden/1")),
        browsers[2].device(&service.endpoint("forbidden/2")),
        browsers[3].device(&service.endpoint("unauthorized/2")),
    ]);
    let (status, answer) = gateway.post(&tuwunel_notify(devices)).await;
    assert_eq!((status, rejected(&answer)), (200, Vec::<String>::new()));
    assert_eq!(service.seen().len(), 4);
}

/// Outside the tests the gateway sends to the push services alone: an endpoint on this
/// machine is a pusher it can never serve, and nothing is sent there.
#[tokio::test]
async fn the_push_services_allowlist_never_reaches_this_machine() {
    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::PushServices).await;
    let browser = Browser::new();
    let devices = json!([browser.device(&service.endpoint("ok/1"))]);
    let (status, answer) = gateway.post(&tuwunel_notify(devices)).await;
    assert_eq!(status, 200);
    assert_eq!(rejected(&answer), std::slice::from_ref(&browser.pushkey));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(service.seen().is_empty());
}

/// The browser gets the small payload, readable only with its keys, with the headers
/// of Web Push and a token signed with the gateway's key for its push service.
#[tokio::test]
async fn the_browser_gets_the_payload_encrypted_with_the_headers_of_web_push() {
    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::Local(service.port)).await;
    let browser = Browser::new();
    let notify = tuwunel_notify(json!([browser.device(&service.endpoint("ok/1"))]));
    let (status, answer) = gateway.post(&notify).await;
    assert_eq!((status, rejected(&answer)), (200, Vec::<String>::new()));

    let seen = service.seen();
    assert_eq!(seen.len(), 1);
    let message = &seen[0];
    assert_eq!(
        browser.read(&message.body),
        Payload {
            room_id: Some("!slw48wfj34rtnrf:example.org".into()),
            event_id: Some("$3957tyerfgewrf384".into()),
            room_name: Some("Mission Control".into()),
            sender_display_name: Some("Major Tom".into()),
            unread: 2,
        }
    );
    // On the way it is ciphertext: nothing of the payload shows.
    for plain in [&b"Mission"[..], b"Major", b"slw48", b"3957", b"unread"] {
        assert!(
            !message.body.windows(plain.len()).any(|w| w == plain),
            "{}",
            String::from_utf8_lossy(plain)
        );
    }
    // Another browser's keys read nothing.
    let stranger = Browser::new();
    assert_eq!(
        ece::decrypt(&message.body, &stranger.secret, &browser.auth),
        None
    );

    let header = |name: &str| {
        message
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_else(|| panic!("no {name}"))
            .to_owned()
    };
    assert_eq!(header("content-encoding"), "aes128gcm");
    assert_eq!(header("content-type"), "application/octet-stream");
    assert_eq!(header("ttl"), "86400");
    assert_eq!(header("urgency"), "high");
    let topic = header("topic");
    assert_eq!(topic.len(), 22);
    let claims = vapid_claims(&header("authorization"), &gateway.public_key);
    assert_eq!(claims["aud"], format!("http://127.0.0.1:{}", service.port));
    assert_eq!(claims["sub"], SUBJECT);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let expires = claims["exp"].as_u64().unwrap();
    assert!(
        expires > now && expires <= now + 12 * 60 * 60 + 60,
        "{expires}"
    );

    // `prio` low is not urgent; a message about the same room has the same topic, one
    // about another room another one.
    let mut low = notify.clone();
    low["notification"]["prio"] = "low".into();
    low["notification"]["event_id"] = "$second".into();
    gateway.post(&low).await;
    let mut elsewhere = notify.clone();
    elsewhere["notification"]["room_id"] = "!other:example.org".into();
    gateway.post(&elsewhere).await;
    let seen = service.seen();
    assert_eq!(seen.len(), 3);
    let value = |seen: &Seen, name: &str| seen.headers[name].to_str().unwrap().to_owned();
    assert_eq!(value(&seen[1], "urgency"), "normal");
    assert_eq!(value(&seen[1], "topic"), topic);
    assert_ne!(value(&seen[2], "topic"), topic);
    assert_eq!(
        browser.read(&seen[1].body).event_id.as_deref(),
        Some("$second")
    );
    // Every message has its own salt and key.
    assert_ne!(seen[0].body[..86], seen[1].body[..86]);
}

/// The pusher the browser app sets (`crate::push::pusher`), as the homeserver hands its
/// data on (all but `url`, which it posts to): the gateway takes it, and the browser
/// reads who wrote in which room.
#[tokio::test]
async fn the_pusher_the_browser_app_sets_is_one_the_gateway_delivers_to() {
    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::Local(service.port)).await;
    let browser = Browser::new();
    let announced = crate::push::Gateway::for_test(&gateway.url, &gateway.public_key);
    let subscription = crate::push::Subscription::for_test(
        &service.endpoint("ok/app"),
        &browser.pushkey,
        &URL_SAFE_NO_PAD.encode(browser.auth),
    );
    let pusher = crate::push::pusher(&announced, &subscription, "en");
    let mut pusher = serde_json::to_value(&pusher).unwrap();
    assert_eq!(pusher["kind"], "http");
    let data = pusher["data"].as_object_mut().unwrap();
    let url = data.remove("url").unwrap();
    assert_eq!(url, gateway.url.as_str());
    // As the homeserver names the device in a notification.
    let device = json!({
        "app_id": pusher["app_id"],
        "pushkey": pusher["pushkey"],
        "pushkey_ts": 1765000000,
        "data": pusher["data"],
        "tweaks": { "sound": "default" }
    });
    assert_eq!(device["app_id"], APP_ID);
    let (status, answer) = gateway.post(&tuwunel_notify(json!([device]))).await;
    assert_eq!((status, rejected(&answer)), (200, Vec::<String>::new()));
    let seen = service.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/ok/app");
    let payload = browser.read(&seen[0].body);
    assert_eq!(payload.room_name.as_deref(), Some("Mission Control"));
    assert_eq!(payload.sender_display_name.as_deref(), Some("Major Tom"));
    assert_eq!(
        payload.room_id.as_deref(),
        Some("!slw48wfj34rtnrf:example.org")
    );
}

/// A notification of counts alone is answered and goes nowhere.
#[tokio::test]
async fn a_count_only_notify_reaches_no_push_service() {
    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::Local(service.port)).await;
    let browser = Browser::new();
    let notify = json!({"notification": {
        "room_id": "!slw48wfj34rtnrf:example.org",
        "counts": {"unread": 0},
        "devices": [browser.device(&service.endpoint("ok/1"))]
    }});
    let (status, answer) = gateway.post(&notify).await;
    assert_eq!(status, 200);
    assert_eq!(answer, json!({"rejected": []}));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(service.seen().is_empty());
}

/// The request is read only up to 64 KiB, must say it is JSON, and must be a
/// notification; only its one path and method are served.
#[tokio::test]
async fn the_request_is_bounded_and_must_be_a_notification() {
    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::Local(service.port)).await;
    let browser = Browser::new();
    let good = serde_json::to_vec(&tuwunel_notify(json!([
        browser.device(&service.endpoint("ok/1"))
    ])))
    .unwrap();

    // Exactly at the limit (blanks after the JSON are still JSON) it is taken ...
    let mut at_limit = good.clone();
    at_limit.resize(MAX_BODY, b' ');
    let (status, answer) = gateway.post_as(at_limit, Some("application/json")).await;
    assert_eq!(status, 200, "{answer}");
    // ... one byte more is too large, whether it says its length or not.
    let mut over = good.clone();
    over.resize(MAX_BODY + 1, b' ');
    gateway.post_too_large(over.clone()).await;
    let chunks: Vec<Result<Vec<u8>, std::io::Error>> =
        over.chunks(1000).map(|chunk| Ok(chunk.to_vec())).collect();
    gateway
        .post_too_large(reqwest::Body::wrap_stream(futures::stream::iter(chunks)))
        .await;
    // A body that goes on and on (400 MB) is not waited for to its end either.
    let endless =
        futures::stream::repeat_with(|| Ok::<_, std::io::Error>(vec![b' '; 4096])).take(100_000);
    gateway
        .post_too_large(reqwest::Body::wrap_stream(endless))
        .await;
    assert_eq!(service.seen().len(), 1, "a body over the limit was sent on");

    // It must say it is JSON, or say nothing about its type ...
    for kind in [
        Some("application/json; charset=utf-8"),
        Some("Application/JSON"),
        None,
    ] {
        let (status, answer) = gateway.post_as(good.clone(), kind).await;
        assert_eq!(status, 200, "{kind:?}: {answer}");
    }
    // ... but not be of another type.
    for kind in [
        "text/plain",
        "application/jsonp",
        "application/x-www-form-urlencoded",
        "",
    ] {
        let (status, answer) = gateway.post_as(good.clone(), Some(kind)).await;
        assert_eq!(
            (status, &answer["errcode"]),
            (415, &json!("M_NOT_JSON")),
            "{kind:?}"
        );
    }
    // Without a type it must still be a notification.
    let (status, answer) = gateway.post_as(b"Major Tom".to_vec(), None).await;
    assert_eq!((status, &answer["errcode"]), (400, &json!("M_NOT_JSON")));
    // And be a notification.
    let (status, answer) = gateway
        .post_as(b"{\"notification\":".to_vec(), Some("application/json"))
        .await;
    assert_eq!((status, &answer["errcode"]), (400, &json!("M_NOT_JSON")));
    let (status, answer) = gateway
        .post_as(b"{\"rejected\": []}".to_vec(), Some("application/json"))
        .await;
    assert_eq!((status, &answer["errcode"]), (400, &json!("M_BAD_JSON")));

    // Another method, another path.
    let response = gateway.client.get(&gateway.url).send().await.unwrap();
    assert_eq!(response.status().as_u16(), 405);
    for path in ["/", "/_matrix/push/v1/notify/x", "/_matrix/push/v2/notify"] {
        let response = gateway
            .client
            .post(format!("{}{path}", gateway.base))
            .header(header::CONTENT_TYPE, "application/json")
            .body(good.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 404, "{path}");
        let answer: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        assert_eq!(answer["errcode"], "M_UNRECOGNIZED");
    }
    // Only the good ones reached the push service.
    assert_eq!(service.seen().len(), 4);
}

/// A push service that answers with a megabyte is read only so far; one that takes
/// its time is waited for. Told to stop, the gateway takes no new request but lets the
/// open ones finish.
#[tokio::test]
async fn stopping_lets_the_open_requests_finish() {
    let service = PushService::start().await;
    let mut gateway = Running::start(Allowlist::Local(service.port)).await;
    let browser = Browser::new();
    let (status, answer) = gateway
        .post(&tuwunel_notify(json!([
            browser.device(&service.endpoint("large/1"))
        ])))
        .await;
    assert_eq!((status, rejected(&answer)), (200, Vec::<String>::new()));

    let slow = tuwunel_notify(json!([browser.device(&service.endpoint("slow/1"))]));
    let open = {
        let client = gateway.client.clone();
        let url = gateway.url.clone();
        let body = serde_json::to_vec(&slow).unwrap();
        tokio::spawn(async move {
            client
                .post(url)
                .header(header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
        })
    };
    // Once the request has reached the push service, the gateway is told to stop.
    for _ in 0..100 {
        if service.seen().iter().any(|seen| seen.path == "/slow/1") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    gateway.stop.take().unwrap().send(()).unwrap();
    let response = open.await.unwrap().unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let answer: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    assert_eq!(rejected(&answer), Vec::<String>::new());
    let served = tokio::time::timeout(Duration::from_secs(5), &mut gateway.done)
        .await
        .expect("the gateway stopped")
        .unwrap();
    assert!(served.is_ok(), "{served:?}");
    // Nobody listens any more.
    assert!(
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(&gateway.url)
            .send()
            .await
            .is_err()
    );
}

/// A push service that sends as much of an answer as is read and then nothing more
/// holds no message up: the answer is read to its limit and not waited on beyond it.
#[tokio::test]
async fn an_answer_is_read_up_to_its_limit_and_no_further() {
    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::Local(service.port)).await;
    let browser = Browser::new();
    let notify = tuwunel_notify(json!([browser.device(&service.endpoint("stall/1"))]));
    let (status, answer) = tokio::time::timeout(Duration::from_secs(5), gateway.post(&notify))
        .await
        .expect("the answer was waited on beyond its limit");
    assert_eq!((status, rejected(&answer)), (200, Vec::<String>::new()));
    assert_eq!(service.seen().len(), 1);
}

/// What the headers refuse is refused at once, also while every turn is taken: a
/// type that is not JSON, two types (whatever they say), a declared length over the
/// limit. A notification waits for its turn.
#[tokio::test]
async fn what_the_headers_refuse_waits_for_no_turn() {
    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::Local(service.port)).await;
    let browser = Browser::new();
    let good = serde_json::to_vec(&tuwunel_notify(json!([
        browser.device(&service.endpoint("ok/1"))
    ])))
    .unwrap();
    let all_turns = gateway
        .gateway
        .notifies
        .acquire_many(u32::try_from(MAX_NOTIFIES).unwrap())
        .await
        .unwrap();
    let at_once = Duration::from_secs(5);

    let refused = tokio::time::timeout(at_once, gateway.post_as(good.clone(), Some("text/plain")))
        .await
        .expect("a type that is not JSON waited for a turn");
    assert_eq!(
        (refused.0, &refused.1["errcode"]),
        (415, &json!("M_NOT_JSON"))
    );

    for second in ["application/json", "text/plain"] {
        let posted = gateway
            .client
            .post(&gateway.url)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_TYPE, second)
            .body(good.clone())
            .send();
        let response = tokio::time::timeout(at_once, posted)
            .await
            .expect("two types waited for a turn")
            .unwrap();
        assert_eq!(response.status().as_u16(), 415, "{second}");
    }

    let mut over = good.clone();
    over.resize(MAX_BODY + 1, b' ');
    gateway.post_too_large(over).await;

    // A notification waits for its turn, and is served once it has one.
    let waiting = {
        let client = gateway.client.clone();
        let url = gateway.url.clone();
        let body = good.clone();
        tokio::spawn(async move {
            client
                .post(url)
                .header(header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());
    assert!(service.seen().is_empty());
    drop(all_turns);
    let response = waiting.await.unwrap().unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(service.seen().len(), 1);
}

/// Whether the other side has closed `stream` (or reset it) within `limit`: it reads
/// to its end in time.
async fn closed_within(stream: &mut TcpStream, limit: Duration) -> bool {
    let mut read = Vec::new();
    tokio::time::timeout(limit, stream.read_to_end(&mut read))
        .await
        .is_ok()
}

/// A client that never finishes its request's headers, and one that sends nothing, are
/// closed once the header time is up: what the internet holds open costs a place for
/// a while, not for good. A connection carries one request: its answer says
/// `Connection: close`, and the connection is closed after it at once.
#[tokio::test]
async fn unfinished_headers_are_closed_in_time_and_a_connection_carries_one_request() {
    let service = PushService::start().await;
    let doors = Doors {
        connections: 8,
        header: Duration::from_secs(1),
    };
    let gateway = Running::start_with(Allowlist::Local(service.port), doors).await;
    let address = gateway.base.trim_start_matches("http://").to_owned();
    let mut unfinished = TcpStream::connect(&address).await.unwrap();
    unfinished
        .write_all(format!("POST {NOTIFY_PATH} HTTP/1.1\r\nHost: gateway\r\n").as_bytes())
        .await
        .unwrap();
    let mut silent = TcpStream::connect(&address).await.unwrap();
    // Asked for one more, the connection is closed all the same, well before the
    // header time is up.
    let mut answered = TcpStream::connect(&address).await.unwrap();
    answered
        .write_all(b"GET /nothing HTTP/1.1\r\nHost: gateway\r\n\r\nGET /more HTTP/1.1\r\n")
        .await
        .unwrap();
    let mut answer = Vec::new();
    tokio::time::timeout(
        Duration::from_millis(500),
        answered.read_to_end(&mut answer),
    )
    .await
    .expect("closed after one answer")
    .unwrap();
    let answer = String::from_utf8_lossy(&answer).to_ascii_lowercase();
    assert!(answer.starts_with("http/1.1 404"), "{answer}");
    assert!(answer.contains("connection: close"), "{answer}");
    assert_eq!(answer.matches("http/1.1").count(), 1, "{answer}");
    for stream in [&mut unfinished, &mut silent] {
        assert!(closed_within(stream, Duration::from_secs(3)).await);
    }
    // And the gateway serves as before.
    let browser = Browser::new();
    let notify = tuwunel_notify(json!([browser.device(&service.endpoint("ok/1"))]));
    let (status, answer) = gateway.post(&notify).await;
    assert_eq!((status, rejected(&answer)), (200, Vec::<String>::new()));
}

/// Beyond the cap, a connection is closed at once; those let in are closed when their
/// header time is up; then a notification gets through as before.
#[tokio::test]
async fn connections_beyond_the_cap_are_closed_and_a_notification_still_gets_through() {
    let service = PushService::start().await;
    let doors = Doors {
        connections: 8,
        header: Duration::from_millis(1500),
    };
    let gateway = Running::start_with(Allowlist::Local(service.port), doors).await;
    let address = gateway.base.trim_start_matches("http://").to_owned();
    let mut held = Vec::new();
    for _ in 0..doors.connections + 50 {
        let mut stream = TcpStream::connect(&address).await.unwrap();
        // Refused already, the write may fail: the read below says.
        let _ = stream
            .write_all(format!("POST {NOTIFY_PATH} HTTP/1.1\r\n").as_bytes())
            .await;
        held.push(stream);
    }
    let soon = futures::future::join_all(
        held.iter_mut()
            .map(|stream| closed_within(stream, Duration::from_millis(500))),
    )
    .await;
    let closed_at_once = soon.iter().filter(|closed| **closed).count();
    assert_eq!(closed_at_once, 50, "{soon:?}");
    let later = futures::future::join_all(
        held.iter_mut()
            .map(|stream| closed_within(stream, Duration::from_secs(5))),
    )
    .await;
    assert!(later.iter().all(|closed| *closed), "{later:?}");
    let browser = Browser::new();
    let notify = tuwunel_notify(json!([browser.device(&service.endpoint("ok/1"))]));
    let (status, answer) = gateway.post(&notify).await;
    assert_eq!((status, rejected(&answer)), (200, Vec::<String>::new()));
}

/// Bodies that are slow to come hold no turn of a notification: one that comes whole
/// is served at once while every turn's worth of them trickles.
#[tokio::test]
async fn slow_bodies_hold_no_turn_of_a_notification() {
    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::Local(service.port)).await;
    let address = gateway.base.trim_start_matches("http://").to_owned();
    let mut trickling = Vec::new();
    for _ in 0..MAX_NOTIFIES {
        let mut stream = TcpStream::connect(&address).await.unwrap();
        let head = format!(
            "POST {NOTIFY_PATH} HTTP/1.1\r\nHost: gateway\r\nContent-Type: application/json\r\n\
             Content-Length: 1000\r\n\r\n{{\"notif"
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        trickling.push(stream);
    }
    // They have all reached the handler.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let browser = Browser::new();
    let notify = tuwunel_notify(json!([browser.device(&service.endpoint("ok/1"))]));
    let (status, answer) = tokio::time::timeout(Duration::from_secs(3), gateway.post(&notify))
        .await
        .expect("a whole notification waited behind bodies that trickle");
    assert_eq!((status, rejected(&answer)), (200, Vec::<String>::new()));
    assert_eq!(service.seen().len(), 1);
    drop(trickling);
}

/// Taking a connection that fails for a moment (it went before it was taken, too
/// many files are open) is tried again; a failure of the listener itself ends the
/// gateway, so that its service manager starts it anew.
#[test]
fn a_failing_listener_ends_the_gateway_and_a_passing_trouble_does_not() {
    use std::io::{Error, ErrorKind};
    for passing_trouble in [
        Error::from(ErrorKind::ConnectionAborted),
        Error::from(ErrorKind::ConnectionReset),
        Error::from(ErrorKind::Interrupted),
        Error::from_raw_os_error(libc::EMFILE),
        Error::from_raw_os_error(libc::ENFILE),
        Error::from_raw_os_error(libc::ENOBUFS),
        Error::from_raw_os_error(libc::ENOMEM),
        Error::from_raw_os_error(libc::ECONNABORTED),
        Error::from_raw_os_error(libc::EPROTO),
        Error::from_raw_os_error(libc::ENETUNREACH),
    ] {
        assert!(passing(&passing_trouble), "{passing_trouble:?}");
    }
    for failure in [
        Error::from_raw_os_error(libc::EBADF),
        Error::from_raw_os_error(libc::EINVAL),
        Error::from_raw_os_error(libc::ENOTSOCK),
        Error::from_raw_os_error(libc::EFAULT),
        Error::other("the listener broke"),
    ] {
        assert!(!passing(&failure), "{failure:?}");
    }
}

/// A server that fails ends `run` with an error, so that the service manager starts the
/// gateway again; one that ends because it was told to is a clean stop, also when
/// requests were still open.
#[tokio::test]
async fn a_server_that_fails_ends_the_gateway_with_an_error() {
    let stopping = tokio::sync::Notify::new();
    let failed = until_served(
        async { Err(std::io::Error::other("the listener broke")) },
        &stopping,
    )
    .await;
    let err = stopped(failed).unwrap_err();
    assert!(err.to_string().contains("server failed"), "{err}");
    assert!(stopped(until_served(async { Ok(()) }, &stopping).await).is_ok());
}

/// What a subscriber of the log collects, kept in memory.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Written {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Everything the gateway logs, at every level, while it handles every kind of
/// notification and answer: counts, kinds and the push service's family, nothing of a
/// notification, a browser, the key or the contact.
#[tokio::test]
async fn the_gateway_logs_counts_and_kinds_only() {
    // tracing remembers for each call site whether anyone listens. While one subscriber
    // is registered, it asks the thread that reaches a call site first: another test's
    // thread, without a subscriber, would make a call site the tests share silent for
    // good. With a second one registered (it takes nothing) it asks every registered
    // subscriber, this one among them; and what was remembered before is asked anew.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new());
    let written = Written::default();
    let writer = written.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .without_time()
        .with_env_filter(tracing_subscriber::EnvFilter::new("off,matrix_rat=trace"))
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();

    let service = PushService::start().await;
    let gateway = Running::start(Allowlist::Local(service.port)).await;
    let browsers: Vec<Browser> = (0..6).map(|_| Browser::new()).collect();
    let mut other_app = browsers[4].device(&service.endpoint("ok/9"));
    other_app["app_id"] = "org.example.other".into();
    let notify = tuwunel_notify(json!([
        browsers[0].device(&service.endpoint("ok/1")),
        browsers[1].device(&service.endpoint("gone/1")),
        browsers[2].device(&service.endpoint("busy/1")),
        browsers[3].device(&service.endpoint("moved/1")),
        other_app,
        browsers[5].device("https://push.example.org/secret-path"),
    ]));
    gateway.post(&notify).await;
    gateway
        .post(&json!({"notification": {"room_id": "!slw48wfj34rtnrf:example.org", "devices": []}}))
        .await;
    gateway
        .post_as(
            b"{\"notification\": \"Major Tom\"}".to_vec(),
            Some("application/json"),
        )
        .await;
    gateway
        .post_as(b"Major Tom".to_vec(), Some("text/plain"))
        .await;
    let mut bad_id = notify.clone();
    bad_id["notification"]["room_id"] = "#exampleroom:example.org".into();
    gateway.post(&bad_id).await;

    // A key file that others may read is said so, without its path.
    let folder = std::env::temp_dir().join(format!("mr-push-log-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let key_file = folder.join("secret-key-name");
    keygen(&key_file).unwrap();
    std::fs::set_permissions(
        &key_file,
        std::os::unix::fs::PermissionsExt::from_mode(0o644),
    )
    .unwrap();
    let _ = Config::new(
        "127.0.0.1:1".parse().unwrap(),
        &key_file,
        SUBJECT.to_owned(),
    )
    .unwrap();
    let key_text = std::fs::read_to_string(&key_file).unwrap();
    let _ = std::fs::remove_dir_all(&folder);

    let log = String::from_utf8(written.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("push gateway: notified"), "{log}");
    assert!(
        log.contains("delivered=1") && log.contains("gone=1"),
        "{log}"
    );
    assert!(
        log.contains("unusable=2") && log.contains("failed=2"),
        "{log}"
    );
    assert!(
        log.contains("service=\"local\"") || log.contains("service=local"),
        "{log}"
    );
    assert!(log.contains("status=429"), "{log}");
    assert!(log.contains("refused a notification"), "{log}");
    assert!(log.contains("other users"), "{log}");
    let mut private: Vec<String> = vec![
        "slw48".into(),
        "3957".into(),
        "Mission".into(),
        "Major".into(),
        "exampleuser".into(),
        "exampleroom".into(),
        "ciphertext".into(),
        "AwgAEnAC".into(),
        "127.0.0.1".into(),
        service.port.to_string(),
        "/ok/".into(),
        "push.example.org".into(),
        "secret-path".into(),
        "secret-key-name".into(),
        "org.example.other".into(),
        "ops@example".into(),
        gateway.public_key.clone(),
        key_text.trim().to_owned(),
    ];
    for browser in &browsers {
        private.push(browser.pushkey.clone());
        private.push(URL_SAFE_NO_PAD.encode(browser.auth));
    }
    for private in private {
        assert!(!log.contains(&private), "{private} in the log:\n{log}");
    }
}

/// The debug output of everything the gateway holds: nothing of the server's key and
/// contact, nor of a notification or a browser.
#[test]
fn the_debug_output_of_the_gateway_holds_nothing_private() {
    let key = VapidKey::generate().unwrap();
    let public_key = key.public_key().to_owned();
    let key_text = key.file_text().to_string();
    let config = Config {
        listen: "192.0.2.7:8787".parse().unwrap(),
        key,
        subject: SUBJECT.to_owned(),
    };
    let gateway = Gateway::new(
        VapidKey::from_file_text(&key_text).unwrap(),
        SUBJECT.to_owned(),
        Allowlist::PushServices,
    )
    .unwrap();
    let browser = Browser::new();
    let notification = match notify::parse(
        &serde_json::to_vec(&tuwunel_notify(json!([
            browser.device("https://fcm.googleapis.com/wp/secret-endpoint")
        ])))
        .unwrap(),
    )
    .unwrap()
    {
        notify::Notify::Event(notification) => notification,
        notify::Notify::CountOnly => panic!("an event"),
    };
    let device = &notification.devices[0];
    let subscription = Subscription::of(
        &device.app_id,
        &device.pushkey,
        device.data.clone(),
        Allowlist::PushServices,
    )
    .unwrap();
    let shown = format!(
        "{config:?} {gateway:?} {notification:?} {:?} {subscription:?} {:?}",
        notification.devices, notification.payload
    );
    let auth = URL_SAFE_NO_PAD.encode(browser.auth);
    for private in [
        "192.0.2.7",
        "8787",
        "ops@example",
        public_key.as_str(),
        key_text.trim(),
        browser.pushkey.as_str(),
        auth.as_str(),
        "secret-endpoint",
        "fcm",
        "slw48",
        "Mission",
        "Major",
    ] {
        assert!(!shown.contains(private), "{private} in {shown}");
    }
    assert!(shown.contains("Google"), "{shown}");
}

/// `run`'s checks: a contact that is not one, or a key file that is not there, end it
/// before it listens.
#[test]
fn run_is_given_a_contact_and_a_key_file() {
    let folder = std::env::temp_dir().join(format!("mr-push-config-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let key_file = folder.join("vapid.key");
    keygen(&key_file).unwrap();
    let listen = "127.0.0.1:8787".parse().unwrap();
    assert!(Config::new(listen, &key_file, SUBJECT.to_owned()).is_ok());
    let err = Config::new(listen, &key_file, "admin".to_owned()).unwrap_err();
    assert!(err.to_string().contains("--subject"), "{err}");
    assert!(Config::new(listen, &folder.join("absent.key"), SUBJECT.to_owned()).is_err());
    let _ = std::fs::remove_dir_all(&folder);
}
