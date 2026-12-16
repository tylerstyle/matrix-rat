//! `matrix-rat push-gateway`: a Matrix push gateway that delivers Web Push, so that the
//! browser app gets notifications while it is closed.
//!
//! The homeserver posts each notification to [`NOTIFY_PATH`] (the Push Gateway API).
//! For each device of the browser app ([`APP_ID`](crate::push::APP_ID)) the gateway sends a small
//! [`Payload`](crate::push::Payload) (who wrote in which room, the unread count; never
//! the message) to that browser's push service: encrypted for that browser alone
//! (RFC 8291) and signed with the gateway's key (VAPID, RFC 8292). It answers the
//! homeserver with the pushkeys whose pushers can go (`rejected`): those it can never
//! serve, and those the push service no longer knows.
//!
//! Both sides are treated as hostile: the request is bounded in size and time and must
//! be a notification in JSON; only the browsers' push services are reached, with
//! timeouts, without following redirects, and their answers are read only so far.
//! Nothing of a notification is logged: counts, kinds and the push service's family
//! only.
//!
//! It is meant to be reached by the homeserver alone (see docs/PUSH-GATEWAY.md): whoever can post
//! to it can make the browsers of everyone whose subscription they know show a
//! notification.

mod deliver;
mod ece;
mod notify;
#[cfg(test)]
mod tests;
mod vapid;

// The reader of what the homeserver posts, for the fuzzers (`crate::fuzzing`).
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) use notify::{MAX_DEVICES as MAX_NOTIFY_DEVICES, Notify, parse as parse_notify};

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use futures::StreamExt as _;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use matrix_sdk::reqwest;
use tokio::net::TcpListener;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;

use self::deliver::{Allowlist, Message, Outcome, Subscription};
use self::vapid::VapidKey;
use crate::logsafe;
use crate::push::{NOTIFY_PATH, WELL_KNOWN_KEY};

pub use self::vapid::{keygen, public_key};

/// The largest request taken. A notification is a few KiB at most, most of it the
/// event's content, which is left behind.
const MAX_BODY: usize = 64 * 1024;

/// How long the request's body may take to arrive.
const READ_TIME: Duration = Duration::from_secs(10);

/// How many notifications are handled at once, and how long one waits for its turn.
const MAX_NOTIFIES: usize = 32;
const QUEUE_TIME: Duration = Duration::from_secs(30);

/// How many messages are on their way to the push services at once, and how long one
/// may take with its wait for a turn.
const MAX_SENDING: usize = 32;
const DELIVER_TIME: Duration = Duration::from_secs(20);

/// How long a message waits before it is tried again when its push service was busy
/// and named no pause of its own.
const RETRY_PAUSE: Duration = Duration::from_secs(1);

/// The longest pause a push service may ask for and the message still be tried again
/// (within [`DELIVER_TIME`]); one that asks for more is not asked again.
const RETRY_MAX: Duration = Duration::from_secs(5);

/// How long the requests that are open get to finish once the gateway is told to stop.
const DRAIN_TIME: Duration = Duration::from_secs(15);

/// How long the gateway pauses when it could not take a connection for a moment (out
/// of file descriptors, say), so that it does not spin.
const ACCEPT_PAUSE: Duration = Duration::from_millis(200);

/// The most a connection buffers of what comes in: the headers of a homeserver's
/// request are a few hundred bytes, and the body is read on.
const MAX_BUFFER: usize = 16 * 1024;

/// Who gets in, and for how long: the gateway faces the internet.
#[derive(Clone, Copy, Debug)]
struct Doors {
    /// Connections served at once; one more is closed at once, without a word.
    connections: usize,
    /// How long a request's headers may take to arrive. A homeserver sends its request
    /// at once. (A connection carries one request: none sits idle.)
    header: Duration,
}

impl Default for Doors {
    fn default() -> Self {
        Self {
            connections: 128,
            header: Duration::from_secs(10),
        }
    }
}

/// base64url, with or without its padding (browsers write it either way).
mod b64 {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD_INDIFFERENT;

    /// The bytes of `text`, if it is base64url of at most `max` bytes. Longer text is
    /// not decoded at all.
    pub fn decode(text: &str, max: usize) -> Option<Vec<u8>> {
        if text.len() > max.div_ceil(3) * 4 {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD_INDIFFERENT.decode(text).ok()?;
        (bytes.len() <= max).then_some(bytes)
    }
}

/// What `matrix-rat push-gateway run` is given, checked.
pub struct Config {
    listen: SocketAddr,
    key: VapidKey,
    subject: String,
}

/// Hand-written: the address, the key and the contact are the server's.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("loopback", &self.listen.ip().is_loopback())
            .finish_non_exhaustive()
    }
}

impl Config {
    /// Checks the contact and reads the key file. What is wrong is said in words that
    /// hold neither the file's path nor its content.
    pub fn new(listen: SocketAddr, key_file: &Path, subject: String) -> anyhow::Result<Self> {
        vapid::check_subject(&subject).map_err(anyhow::Error::msg)?;
        let key = vapid::read_key_file(key_file)?;
        Ok(Self {
            listen,
            key,
            subject,
        })
    }
}

/// What `keygen` says after the public key, on standard error.
pub fn keygen_hint() -> String {
    format!(
        "matrix-rat push-gateway: key written. Its public key (above) goes into the server's \
         /.well-known/matrix/client as \"{WELL_KNOWN_KEY}\": {{\"url\": \
         \"https://<server>{NOTIFY_PATH}\", \"vapid_public_key\": \"<public key>\"}}"
    )
}

/// `matrix-rat push-gateway run`: serves until SIGTERM, SIGHUP or `Ctrl-C`, then lets the
/// requests that are open finish (for [`DRAIN_TIME`] at most). Says one line on
/// standard error when it listens. Should the server fail, it ends with an error, so
/// that the service manager starts it again (`Restart=on-failure`).
pub async fn run(config: Config) -> anyhow::Result<()> {
    let Config {
        listen,
        key,
        subject,
    } = config;
    let mut signals = Signals::new().context("could not listen for signals")?;
    let listener = TcpListener::bind(listen)
        .await
        .context("could not listen on the address of --listen")?;
    let gateway = Arc::new(Gateway::new(key, subject, Allowlist::PushServices)?);
    tracing::info!(
        loopback = listen.ip().is_loopback(),
        "push gateway: listening"
    );
    eprintln!("matrix-rat push-gateway: listening");
    let stop = async move { signals.stop().await };
    stopped(serve(listener, gateway, Doors::default(), stop).await)
}

/// How `run` ends once the server has: cleanly when it was told to stop, with an error
/// when it failed. Logs which (an error by its kind).
fn stopped(served: std::io::Result<()>) -> anyhow::Result<()> {
    match served {
        Ok(()) => {
            tracing::info!("push gateway: stopped");
            Ok(())
        }
        Err(err) => {
            tracing::error!(why = %logsafe::kind(&err), "push gateway: the server failed");
            Err(anyhow::Error::new(err).context("the push gateway's server failed"))
        }
    }
}

/// The signals that end the gateway (those that end `serve` too: a hangup ends a
/// program without a terminal that does not handle it, without its drain).
struct Signals {
    terminate: Signal,
    interrupt: Signal,
    hangup: Signal,
}

impl Signals {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
            hangup: signal(SignalKind::hangup())?,
        })
    }

    async fn stop(&mut self) {
        tokio::select! {
            _ = self.terminate.recv() => {}
            _ = self.interrupt.recv() => {}
            _ = self.hangup.recv() => {}
        }
    }
}

/// Serves on `listener`, through `doors`, until `stop` ends; then no new connection
/// is taken, and the open requests get [`DRAIN_TIME`] to finish. The server's error,
/// should it fail, is handed on.
async fn serve(
    listener: TcpListener,
    gateway: Arc<Gateway>,
    doors: Doors,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let stopping = Arc::new(tokio::sync::Notify::new());
    let told = Arc::clone(&stopping);
    let stop = async move {
        stop.await;
        tracing::info!("push gateway: stopping");
        told.notify_one();
    };
    until_served(accept(listener, router(gateway), doors, stop), &stopping).await
}

/// Takes connections until `stop` ends and serves one HTTP/1.1 request on each, as
/// many at once as `doors` let in. A connection that sends no request in time (or
/// never finishes its headers) is closed: what the internet holds open costs a place
/// for a while, not for good. Once stopped, the connections
/// finish the request they are at and close; this ends when they all have.
async fn accept(
    listener: TcpListener,
    app: Router,
    doors: Doors,
    stop: impl Future<Output = ()>,
) -> std::io::Result<()> {
    let places = Arc::new(Semaphore::new(doors.connections));
    let (closing, closed) = watch::channel(false);
    let mut connections = JoinSet::new();
    // Said once while connections are turned away, not once for each.
    let mut full = false;
    tokio::pin!(stop);
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = &mut stop => break,
        };
        while connections.try_join_next().is_some() {}
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(err) if passing(&err) => {
                tracing::warn!(why = %logsafe::Why::Io(err.kind()), "push gateway: could not take a connection");
                tokio::select! {
                    () = tokio::time::sleep(ACCEPT_PAUSE) => continue,
                    () = &mut stop => break,
                }
            }
            // The listener itself has failed: the gateway ends with the error, and
            // its service manager starts it anew.
            Err(err) => return Err(err),
        };
        let Ok(place) = Arc::clone(&places).try_acquire_owned() else {
            if !full {
                tracing::warn!("push gateway: too many connections at once; more are closed");
                full = true;
            }
            drop(stream);
            continue;
        };
        full = false;
        let service = TowerToHyperService::new(app.clone());
        let mut closed = closed.clone();
        connections.spawn(async move {
            let _place = place;
            let mut http = http1::Builder::new();
            // One request a connection, answered with `Connection: close`. Kept open,
            // a connection would be closed by the gateway at some point while the
            // homeserver (or a proxy before it) holds it for its next request, which
            // then fails, and a notification is not sent again by every homeserver.
            // A new connection costs little next to the push service's HTTPS.
            http.timer(TokioTimer::new())
                .keep_alive(false)
                .header_read_timeout(doors.header)
                .max_buf_size(MAX_BUFFER);
            let connection = http.serve_connection(TokioIo::new(stream), service);
            tokio::pin!(connection);
            tokio::select! {
                // How it ended (closed by the other side, timed out, not HTTP) is
                // nothing to log for each connection.
                _ = connection.as_mut() => {}
                () = closing_time(&mut closed) => {
                    connection.as_mut().graceful_shutdown();
                    let _ = connection.await;
                }
            }
        });
    }
    drop(listener);
    let _ = closing.send(true);
    while connections.join_next().await.is_some() {}
    Ok(())
}

/// Whether taking a connection failed for a moment, and taking the next one may work:
/// the connection went before it was taken (Linux hands on its network errors too),
/// or the process or the system is short of file descriptors or memory. Anything else
/// is a failure of the listener itself.
fn passing(err: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        err.kind(),
        ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::Interrupted
            | ErrorKind::WouldBlock
            | ErrorKind::TimedOut
            | ErrorKind::OutOfMemory
    ) || err.raw_os_error().is_some_and(|code| {
        [
            libc::EMFILE,
            libc::ENFILE,
            libc::ENOBUFS,
            libc::ENOMEM,
            libc::EPROTO,
            libc::EPERM,
            libc::ENETDOWN,
            libc::ENOPROTOOPT,
            libc::EHOSTDOWN,
            libc::ENONET,
            libc::EHOSTUNREACH,
            libc::EOPNOTSUPP,
            libc::ENETUNREACH,
        ]
        .contains(&code)
    })
}

/// Waits until the gateway is stopping (or whoever would say so is gone).
async fn closing_time(closed: &mut watch::Receiver<bool>) {
    let _ = closed.wait_for(|closed| *closed).await;
}

/// Waits for `server` to end, and once it was told to stop (`stopping`), for
/// [`DRAIN_TIME`] at most. A server that ends with an error hands it on; one that is
/// stopped while requests are still open has stopped all the same.
async fn until_served(
    server: impl Future<Output = std::io::Result<()>>,
    stopping: &tokio::sync::Notify,
) -> std::io::Result<()> {
    tokio::select! {
        served = server => served,
        () = async {
            stopping.notified().await;
            tokio::time::sleep(DRAIN_TIME).await;
        } => {
            tracing::warn!("push gateway: stopped before every request was answered");
            Ok(())
        }
    }
}

fn router(gateway: Arc<Gateway>) -> Router {
    Router::new()
        .route(NOTIFY_PATH, post(notified))
        .fallback(unknown)
        .with_state(gateway)
}

/// The gateway while it runs: its key, where it may send, and its client.
struct Gateway {
    key: VapidKey,
    subject: String,
    allow: Allowlist,
    http: reqwest::Client,
    notifies: Semaphore,
    sending: Semaphore,
}

/// Hand-written: the key and the contact stay out.
impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("allow", &self.allow)
            .finish_non_exhaustive()
    }
}

impl Gateway {
    fn new(key: VapidKey, subject: String, allow: Allowlist) -> anyhow::Result<Self> {
        // No proxy from the environment: the endpoints are the browsers' addresses, and
        // the push services are reached directly.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(deliver::CONNECT_TIME)
            .timeout(deliver::SEND_TIME)
            .https_only(allow.https_only())
            .no_proxy()
            .user_agent(concat!(
                "matrix-rat-push-gateway/",
                env!("CARGO_PKG_VERSION")
            ))
            .build()
            .context("could not set up the client for the push services")?;
        Ok(Self {
            key,
            subject,
            allow,
            http,
            notifies: Semaphore::new(MAX_NOTIFIES),
            sending: Semaphore::new(MAX_SENDING),
        })
    }

    /// Sends a notification to its devices, at the same time, and returns the pushkeys
    /// whose pushers can go. Logs the counts.
    async fn deliver(&self, notification: notify::Notification) -> Vec<String> {
        let devices = notification.devices.len();
        let mut rejected: Vec<String> = Vec::new();
        let mut reject = |pushkey: String| {
            if !rejected.contains(&pushkey) {
                rejected.push(pushkey);
            }
        };
        let mut unusable = 0usize;
        let mut usable = Vec::with_capacity(devices);
        for device in notification.devices {
            match Subscription::of(&device.app_id, &device.pushkey, device.data, self.allow) {
                Ok(subscription) => usable.push((device.pushkey, subscription)),
                Err(why) => {
                    tracing::debug!(why = why.name(), "push gateway: a pusher it cannot serve");
                    unusable += 1;
                    reject(device.pushkey);
                }
            }
        }
        let room_id = notification.payload.room_id.as_deref();
        let outcomes = futures::future::join_all(usable.iter().map(|(_, subscription)| {
            self.send_one(
                subscription,
                &notification.json,
                room_id,
                notification.urgent,
            )
        }))
        .await;
        let (mut delivered, mut gone, mut failed) = (0usize, 0usize, 0usize);
        for ((pushkey, _), outcome) in usable.into_iter().zip(outcomes) {
            match outcome {
                Outcome::Delivered => delivered += 1,
                Outcome::Gone => {
                    gone += 1;
                    reject(pushkey);
                }
                Outcome::Failed | Outcome::Busy(_) => failed += 1,
            }
        }
        tracing::info!(
            devices,
            delivered,
            gone,
            unusable,
            failed,
            "push gateway: notified"
        );
        rejected
    }

    /// Sends `message` once, in a turn of its own: a message that waits for its second
    /// try holds none.
    async fn send_in_turn(&self, subscription: &Subscription, message: &Message<'_>) -> Outcome {
        let Ok(_turn) = self.sending.acquire().await else {
            return Outcome::Failed;
        };
        deliver::send(&self.http, &self.key, &self.subject, subscription, message).await
    }

    async fn send_one(
        &self,
        subscription: &Subscription,
        payload: &[u8],
        room_id: Option<&str>,
        urgent: bool,
    ) -> Outcome {
        let message = Message {
            payload,
            topic: room_id.map(|room_id| subscription.topic(room_id)),
            urgent,
        };
        // A push service that was busy or could not be reached is asked once more,
        // after the pause it asked for: a moment's trouble does not cost a
        // notification. The homeserver is not asked to send it again instead: how a
        // homeserver handles an error answer differs from one server to the next.
        let sending = async {
            let first = self.send_in_turn(subscription, &message).await;
            let Outcome::Busy(wait) = first else {
                return first;
            };
            let pause = wait.unwrap_or(RETRY_PAUSE);
            if pause > RETRY_MAX {
                return Outcome::Failed;
            }
            tokio::time::sleep(pause).await;
            self.send_in_turn(subscription, &message).await
        };
        match tokio::time::timeout(DELIVER_TIME, sending).await {
            Ok(Outcome::Busy(_)) => Outcome::Failed,
            Ok(outcome) => outcome,
            Err(_) => {
                tracing::warn!(
                    service = subscription.service().name(),
                    "push gateway: timed out"
                );
                Outcome::Failed
            }
        }
    }
}

/// `POST /_matrix/push/v1/notify`. What the headers alone refuse is refused at once,
/// without waiting for a turn; the body is read before the turn is waited for, so that
/// a body that is slow to come holds none (how many bodies are read at once is
/// bounded by the connections let in).
async fn notified(State(gateway): State<Arc<Gateway>>, headers: HeaderMap, body: Body) -> Response {
    if !may_be_json(&headers) {
        tracing::warn!("push gateway: refused a body that is not JSON by its type");
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "M_NOT_JSON",
            "the body must be application/json",
        );
    }
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if declared.is_some_and(|length| length > MAX_BODY as u64) {
        return too_large();
    }
    let body = match tokio::time::timeout(READ_TIME, read_body(body)).await {
        Ok(Ok(body)) => body,
        Ok(Err(BodyError::TooLarge)) => return too_large(),
        Ok(Err(BodyError::Broken)) => {
            tracing::warn!("push gateway: the body could not be read");
            return error(
                StatusCode::BAD_REQUEST,
                "M_UNKNOWN",
                "the body could not be read",
            );
        }
        Err(_) => {
            tracing::warn!("push gateway: the body took too long");
            return error(
                StatusCode::REQUEST_TIMEOUT,
                "M_UNKNOWN",
                "the body took too long",
            );
        }
    };
    let Ok(Ok(_turn)) = tokio::time::timeout(QUEUE_TIME, gateway.notifies.acquire()).await else {
        tracing::warn!("push gateway: too many notifications at once");
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "M_LIMIT_EXCEEDED",
            "too many notifications at once",
        );
    };
    match notify::parse(&body) {
        Err(refused) => {
            let (code, words) = refused.says();
            tracing::warn!(why = words, "push gateway: refused a notification");
            error(StatusCode::BAD_REQUEST, code, words)
        }
        Ok(notify::Notify::CountOnly) => {
            tracing::debug!("push gateway: dropped a notification of counts only");
            answer(Vec::new())
        }
        Ok(notify::Notify::Event(notification)) => answer(gateway.deliver(notification).await),
    }
}

/// Whether the request's body may be JSON: it says so (`application/json`, with or
/// without parameters such as `charset`), or it says nothing. A request without a type
/// is taken (and must then parse as a notification all the same): a homeserver that
/// leaves the header out would otherwise have every push refused, and nobody would
/// see why. A type that is another one is refused, and so are two types, whatever they
/// say: which of them would count is anybody's guess.
fn may_be_json(headers: &HeaderMap) -> bool {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    match (types.next(), types.next()) {
        (None, _) => true,
        (Some(value), None) => value
            .to_str()
            .ok()
            .and_then(|value| value.split(';').next())
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json")),
        (Some(_), Some(_)) => false,
    }
}

enum BodyError {
    TooLarge,
    Broken,
}

/// The request's body, read up to [`MAX_BODY`] and no further.
async fn read_body(body: Body) -> Result<Vec<u8>, BodyError> {
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| BodyError::Broken)?;
        if bytes.len() + chunk.len() > MAX_BODY {
            return Err(BodyError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The answer to a notification: the pushkeys whose pushers can go.
fn answer(rejected: Vec<String>) -> Response {
    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "rejected": rejected })),
    )
        .into_response()
}

fn too_large() -> Response {
    tracing::warn!("push gateway: refused a body that is too large");
    error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "M_TOO_LARGE",
        "the body is too large",
    )
}

/// Any other path.
async fn unknown() -> Response {
    error(StatusCode::NOT_FOUND, "M_UNRECOGNIZED", "unknown request")
}

fn error(status: StatusCode, code: &'static str, words: &'static str) -> Response {
    (
        status,
        axum::Json(serde_json::json!({ "errcode": code, "error": words })),
    )
        .into_response()
}
