//! Adding a device to this account with a QR code (MSC4388, or MSC4108 where the server
//! has only that): the SDK's side of the popup in [`crate::grant`].
//!
//! The SDK runs the whole exchange as one future; dropping it ends the exchange. What it
//! reports on the way becomes the [`GrantStep`]s the popup follows.

use std::time::Duration;

use futures::StreamExt;
use matrix_sdk::authentication::oauth::qrcode::{
    CheckCodeSender, GeneratedQrProgress, GrantLoginProgress, LoginFailureReason,
    QRCodeGrantLoginError, QrAuthMessage,
};
use matrix_sdk::{AuthApi, Client};
use tokio::sync::mpsc::UnboundedReceiver;
use url::Url;

use super::auth::https_or_loopback;
use crate::rt;

/// How long the code is waited on, and after the scan the rest: the time the servers
/// known give a session of theirs. The SDK does not pass on what this server said, and
/// notices the end by itself only when the server says that the session is gone.
pub(super) const PATIENCE: Duration = Duration::from_secs(10 * 60);

/// The longest approval address that is shown and opened, in bytes.
const ADDRESS_MAX: usize = 2048;

/// Whether this login can add a device with a QR code, as far as the servers go. (That
/// this device has the account's signing keys is known without asking.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantSupport {
    Offered,
    /// The server has it, but only for sessions that logged in by the browser.
    NeedsBrowserLogin,
    NotOffered,
    /// The server could not be asked, or did not answer in time.
    Unknown,
}

/// What the QR code holds.
#[derive(Clone, PartialEq, Eq)]
pub struct CodeData(pub Vec<u8>);

/// Whoever has it can start a login: not for a log.
impl std::fmt::Debug for CodeData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodeData")
    }
}

/// How far adding a device has come.
#[derive(Clone, PartialEq, Eq)]
pub enum GrantStep {
    /// The code to show.
    Code(CodeData),
    /// Another device scanned it, and shows two digits to be typed here.
    Scanned,
    /// The digits were right. The login is approved in a browser, at `address`.
    Approve {
        address: String,
        /// The address is at the server this session logs in at. It comes from the other
        /// device, which could name any.
        at_login_server: bool,
    },
    /// The other device is logged in and gets the keys.
    Keys,
    Done,
    Ended(GrantEnd),
}

/// Never prints the code or the address.
impl std::fmt::Debug for GrantStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Code(_) => f.write_str("Code"),
            Self::Scanned => f.write_str("Scanned"),
            Self::Approve {
                at_login_server, ..
            } => write!(f, "Approve(at_login_server: {at_login_server})"),
            Self::Keys => f.write_str("Keys"),
            Self::Done => f.write_str("Done"),
            Self::Ended(end) => write!(f, "Ended({end:?})"),
        }
    }
}

/// Why it ended without a new device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantEnd {
    /// The code (or the approval) was not used in time.
    Expired,
    /// The digits typed are not those of the device that scanned the code.
    WrongDigits,
    /// This device does not have the account's signing keys, so it has none to give.
    NoKeys,
    NotOffered,
    NeedsBrowserLogin,
    /// The address to approve the login at is not one to open.
    BadAddress,
    /// The other device said it was cancelled there.
    CancelledThere,
    /// It was refused on the approval page, or the approval came too late.
    NotApproved,
    /// The other device said it was logged in, but the server does not list it.
    NotListed,
    /// The other device cannot do this kind of login, or not the way this one does.
    NoCommonWay,
    /// The server did not answer in time, or could not be reached.
    Unreachable,
    /// The server refused a request because there were too many: while they wait for each
    /// other, both devices ask it once a second, and Continuwuity by default lets one
    /// address ask thirty times a minute without a login.
    TooManyRequests,
    Failed,
}

impl From<&QRCodeGrantLoginError> for GrantEnd {
    fn from(err: &QRCodeGrantLoginError) -> Self {
        use QRCodeGrantLoginError as E;
        if matches!(
            crate::logsafe::kind(err),
            crate::logsafe::Why::Http { status: 429, .. }
        ) {
            return Self::TooManyRequests;
        }
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "a reason nobody here knows is the other device's own word"
        )]
        match err {
            E::MissingSecretsBackup(_) => Self::NoKeys,
            E::InvalidCheckCode => Self::WrongDigits,
            E::NotFound => Self::Expired,
            E::NoSupportedProtocols => Self::NotOffered,
            // Refused on the approval page: the SDK has no word of its own for it here.
            E::UnexpectedMessage { received, .. }
                if matches!(**received, QrAuthMessage::LoginDeclined) =>
            {
                Self::NotApproved
            }
            E::UnsupportedProtocol(_) | E::UnexpectedMessage { .. } => Self::NoCommonWay,
            E::DeviceNotFound => Self::NotListed,
            E::LoginFailure { reason } => match reason {
                LoginFailureReason::AuthorizationExpired => Self::NotApproved,
                LoginFailureReason::UserCancelled => Self::CancelledThere,
                LoginFailureReason::UnsupportedProtocol
                | LoginFailureReason::UnexpectedMessageReceived => Self::NoCommonWay,
                LoginFailureReason::DeviceNotFound => Self::NotListed,
                _ => Self::Failed,
            },
            E::SecureChannel(cause)
                if matches!(crate::logsafe::kind(cause), crate::logsafe::Why::Network(_)) =>
            {
                Self::Unreachable
            }
            E::SecureChannel(_) | E::DeviceIDAlreadyInUse | E::Unknown(_) => Self::Failed,
        }
    }
}

/// Asks what the servers offer this login: one to three small requests.
pub(super) async fn support(client: &Client, budget: Duration) -> GrantSupport {
    rt::timeout(budget, ask_support(client))
        .await
        .unwrap_or(GrantSupport::Unknown)
}

async fn ask_support(client: &Client) -> GrantSupport {
    let oauth = client.oauth();
    if !matches!(client.auth_api(), Some(AuthApi::OAuth(_))) {
        // Logging in by the browser would help only where the server then offers it.
        return match oauth.cached_server_metadata().await {
            Ok(metadata) if metadata.device_authorization_endpoint.is_some() => {
                GrantSupport::NeedsBrowserLogin
            }
            Ok(_) => GrantSupport::NotOffered,
            Err(err) if err.is_not_supported() => GrantSupport::NotOffered,
            Err(err) => {
                tracing::debug!(why = %crate::logsafe::kind(&err), "could not ask how the server logs in");
                GrantSupport::Unknown
            }
        };
    }
    match oauth.check_qr_grant_login_support().await {
        Ok(support) if support.can_generate() => GrantSupport::Offered,
        Ok(_) => GrantSupport::NotOffered,
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not ask for the login by a QR code");
            GrantSupport::Unknown
        }
    }
}

/// The approval address as it is shown and opened: https, or http on this machine (and
/// elsewhere where `plain_http`: the homeserver of the login is on plain http itself);
/// without a name or a password in front of the host, which only serve to make an
/// address look like another.
pub(super) fn approval_address(url: &Url, plain_http: bool) -> Option<String> {
    ((https_or_loopback(url) || (plain_http && url.scheme() == "http"))
        && url.username().is_empty()
        && url.password().is_none()
        && url.as_str().len() <= ADDRESS_MAX)
        .then(|| url.to_string())
}

/// Whether `url` is at the server this session logs in at.
async fn at_login_server(client: &Client, url: &Url, budget: Duration) -> bool {
    let Ok(Ok(metadata)) = rt::timeout(budget, client.oauth().cached_server_metadata()).await
    else {
        return false;
    };
    let endpoint = metadata.device_authorization_endpoint.as_ref();
    same_server(url, &metadata.issuer)
        || endpoint.is_some_and(|endpoint| same_server(url, endpoint))
}

/// The same scheme, host and port. Another port of the same host can be somebody else's.
fn same_server(url: &Url, server: &Url) -> bool {
    url.origin().is_tuple() && url.origin() == server.origin()
}

/// Makes a code and sees the exchange through, telling `tell` each step. `digits` brings
/// what the user typed; `budget` is for one request, `patience` for the code and for what
/// comes after its scan. Returns how it ended: [`GrantStep::Done`] or
/// [`GrantStep::Ended`]. Dropping it ends the exchange.
pub(super) async fn run(
    client: &Client,
    mut digits: UnboundedReceiver<u8>,
    budget: Duration,
    patience: Duration,
    tell: impl Fn(GrantStep),
) -> GrantStep {
    if !matches!(client.auth_api(), Some(AuthApi::OAuth(_))) {
        return GrantStep::Ended(GrantEnd::NeedsBrowserLogin);
    }
    let grant = client.oauth().grant_login_with_qr_code().generate();
    let mut progress = Box::pin(grant.subscribe_to_progress());
    let mut exchange = std::future::IntoFuture::into_future(grant);
    let mut check: Option<CheckCodeSender> = None;
    // Up to the code these are requests, one after the other; then people.
    let mut limit = Box::pin(rt::sleep(budget.saturating_mul(3)));
    let mut out_of_time = GrantEnd::Unreachable;
    loop {
        tokio::select! {
            ended = &mut exchange => return match ended {
                Ok(()) => GrantStep::Done,
                Err(err) => {
                    let end = GrantEnd::from(&err);
                    tracing::info!(?end, why = %crate::logsafe::kind(&err), "a device was not added");
                    GrantStep::Ended(end)
                }
            },
            Some(news) = progress.next() => match news {
                GrantLoginProgress::Starting | GrantLoginProgress::Done => {}
                GrantLoginProgress::EstablishingSecureChannel(
                    GeneratedQrProgress::QrReady(data),
                ) => {
                    limit = Box::pin(rt::sleep(patience));
                    out_of_time = GrantEnd::Expired;
                    tell(GrantStep::Code(CodeData(data.to_bytes())));
                }
                GrantLoginProgress::EstablishingSecureChannel(
                    GeneratedQrProgress::QrScanned(sender),
                ) => {
                    limit = Box::pin(rt::sleep(patience));
                    check = Some(sender);
                    tell(GrantStep::Scanned);
                }
                GrantLoginProgress::WaitingForAuth { verification_uri, continuation_sender } => {
                    let Some(address) = approval_address(&verification_uri, false) else {
                        // Tells the other device, which waits for the approval.
                        let _ = continuation_sender.cancel().await;
                        let _ = rt::timeout(budget, &mut exchange).await;
                        tracing::info!("a device was not added: its approval address is not one to open");
                        return GrantStep::Ended(GrantEnd::BadAddress);
                    };
                    // Not "approved": the other device was told to go on already, and the
                    // SDK reads what it says next only after this. Waiting for the user
                    // here would leave them stuck who approve on another machine.
                    let _ = continuation_sender.confirm().await;
                    limit = Box::pin(rt::sleep(patience));
                    let at_login_server = at_login_server(client, &verification_uri, budget).await;
                    tell(GrantStep::Approve { address, at_login_server });
                }
                GrantLoginProgress::SyncingSecrets => tell(GrantStep::Keys),
            },
            Some(typed) = digits.recv() => {
                // Once: a wrong code ends the exchange.
                if let Some(check) = check.take() {
                    let _ = check.send(typed).await;
                }
            }
            () = &mut limit => {
                tracing::info!(end = ?out_of_time, "a device was not added");
                return GrantStep::Ended(out_of_time);
            }
        }
    }
}

/// The new device of the tests: a plain client of the SDK that scans a code, as the app
/// on a phone does.
#[cfg(all(test, not(target_family = "wasm")))]
pub(super) mod scanner {
    use futures::StreamExt;
    use matrix_sdk::Client;
    use matrix_sdk::authentication::oauth::ClientRegistrationData;
    use matrix_sdk::authentication::oauth::qrcode::{
        LoginProgress, QRCodeLoginError, QrCodeData, QrProgress,
    };
    use matrix_sdk::authentication::oauth::registration::{
        ApplicationType, ClientMetadata, Localized, OAuthGrantType,
    };
    use matrix_sdk::ruma::serde::Raw;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use url::Url;

    /// What the new device shows.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Shows {
        Digits(u8),
        UserCode(String),
    }

    /// Scans `code` with a client of its own; what it shows, and how it went.
    pub fn scan(
        code: &[u8],
        homeserver: &str,
    ) -> (
        UnboundedReceiver<Shows>,
        tokio::task::JoinHandle<Result<Client, QRCodeLoginError>>,
    ) {
        let (shows, shown) = unbounded_channel();
        let data = QrCodeData::from_bytes(code).expect("the code holds a login");
        let homeserver = homeserver.to_owned();
        let task = tokio::spawn(async move {
            let client = Client::builder()
                .homeserver_url(homeserver)
                .handle_refresh_tokens()
                .build()
                .await
                .expect("a client");
            // Tuwunel registers no client without a redirect address, although this one
            // never uses it.
            let metadata = ClientMetadata::new(
                ApplicationType::Native,
                vec![
                    OAuthGrantType::AuthorizationCode {
                        redirect_uris: vec![Url::parse("http://127.0.0.1/").expect("an address")],
                    },
                    OAuthGrantType::DeviceCode,
                ],
                Localized::new(Url::parse("https://example.org/").expect("an address"), []),
            );
            let registration =
                ClientRegistrationData::new(Raw::new(&metadata).expect("metadata as JSON"));
            let oauth = client.oauth();
            let login = oauth.login_with_qr_code(Some(&registration)).scan(&data);
            let mut progress = Box::pin(login.subscribe_to_progress());
            let watching = tokio::spawn(async move {
                while let Some(news) = progress.next().await {
                    let _ = match news {
                        LoginProgress::EstablishingSecureChannel(QrProgress { check_code }) => {
                            shows.send(Shows::Digits(check_code))
                        }
                        LoginProgress::WaitingForToken { user_code } => {
                            shows.send(Shows::UserCode(user_code))
                        }
                        LoginProgress::Starting
                        | LoginProgress::SyncingSecrets
                        | LoginProgress::Done => Ok(()),
                    };
                }
            });
            let ended = login.await;
            watching.abort();
            ended.map(|()| client)
        });
        (shown, task)
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
pub(super) mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};

    use matrix_sdk::authentication::SessionTokens;
    use matrix_sdk::authentication::oauth::{ClientId, OAuthSession, UserSession};
    use matrix_sdk::{AuthSession, SessionMeta};
    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;

    use super::scanner::{Shows, scan};
    use super::*;
    use crate::matrix::devices::{Devices, DevicesCmd, DevicesEvent};
    use crate::matrix::spaces::fake;
    use crate::matrix::{MatrixEvent, MatrixEventRx, matrix_event_channel};

    /// What the fake server keeps: the rendezvous sessions, and what was approved.
    #[derive(Default)]
    pub(in crate::matrix) struct State {
        sessions: HashMap<String, (String, u64)>,
        next: u64,
        /// The sessions are gone, as after their time.
        pub expired: bool,
        /// Whether the login was approved (or refused) on the page.
        pub approved: Option<bool>,
        /// The server answers every question about a session with "too many requests".
        limited: bool,
        /// The server names no way to log a device in from another.
        pub no_device_grant: bool,
        /// Where the approval page is said to be; at the server unless set.
        pub page: Option<String>,
        /// Requests with one of these in their method and path ("PUT /…") are never
        /// answered.
        pub silent: Vec<&'static str>,
        /// Requests whose path has this in it are answered with an error.
        pub failing: Option<&'static str>,
        /// Requests whose path has the first in it are sent on to the second.
        pub moved: Option<(&'static str, &'static str)>,
        /// So many more questions about a session are answered with "too many requests".
        pub slow_down: usize,
        /// The device the last login by a code asked for, which its tokens are of.
        device: Option<String>,
        /// Who that is was asked, as the SDK does before it tells anybody of the tokens.
        pub said: bool,
        /// The answer to that question from then on, if not the device that was asked for.
        pub then: Option<fake::Reply>,
        /// The keys of the new device are not taken, as of another device than the one the
        /// tokens are of; until then, that question is answered with "too many requests".
        pub keys_first: bool,
        keys_refused: bool,
    }

    /// A homeserver with a login server of its own and a rendezvous for QR codes.
    pub(in crate::matrix) async fn server() -> (fake::Server, Arc<Mutex<State>>) {
        let state = Arc::new(Mutex::new(State::default()));
        let base: Arc<OnceLock<String>> = Arc::default();
        let (seen, at) = (state.clone(), base.clone());
        let server = fake::Server::answering(
            json!({}),
            Box::new(move |request| answer(request, &seen, at.get()?)),
        )
        .await;
        let _ = base.set(server.url.clone());
        (server, state)
    }

    fn not_found() -> fake::Reply {
        let body = json!({ "errcode": "M_NOT_FOUND", "error": "gone" });
        fake::Reply::Status(404, body.to_string())
    }

    fn answer(request: &fake::Request, state: &Mutex<State>, base: &str) -> Option<fake::Reply> {
        const RENDEZVOUS: &str = "/_matrix/client/unstable/io.element.msc4388/rendezvous";
        let mut state = state.lock().unwrap();
        let path = request.path.as_str();
        let body = || serde_json::from_str::<serde_json::Value>(&request.body).unwrap();
        let reply = |value: serde_json::Value| Some(fake::Reply::Json(value.to_string()));
        let whole = format!("{} {path}", request.method);
        if state.silent.iter().any(|part| whole.contains(part)) {
            return Some(fake::Reply::Never);
        }
        if state.failing.is_some_and(|part| path.contains(part)) {
            let body = json!({ "errcode": "M_UNKNOWN", "error": "raw words of the server" });
            return Some(fake::Reply::Status(500, body.to_string()));
        }
        if let Some((_, to)) = state.moved.filter(|(part, _)| path.contains(part)) {
            return Some(fake::Reply::Moved(to.to_owned()));
        }
        let polled = request.method == "GET" && path.contains("/rendezvous/");
        if polled && state.slow_down > 0 {
            state.slow_down -= 1;
            let body = json!({ "errcode": "M_LIMIT_EXCEEDED", "error": "slow down" });
            return Some(fake::Reply::Status(429, body.to_string()));
        }
        if path.ends_with("/auth_metadata") {
            let mut metadata = json!({
                "issuer": base,
                "authorization_endpoint": format!("{base}/oauth/authorize"),
                "token_endpoint": format!("{base}/oauth/token"),
                "registration_endpoint": format!("{base}/oauth/register"),
                "revocation_endpoint": format!("{base}/oauth/revoke"),
                "response_types_supported": ["code"],
                "response_modes_supported": ["query", "fragment"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "code_challenge_methods_supported": ["S256"],
            });
            if !state.no_device_grant {
                metadata["device_authorization_endpoint"] = json!(format!("{base}/oauth/device"));
                metadata["grant_types_supported"] = json!([
                    "authorization_code",
                    "refresh_token",
                    "urn:ietf:params:oauth:grant-type:device_code"
                ]);
            }
            return reply(metadata);
        }
        if let Some(rest) = path.strip_prefix(RENDEZVOUS) {
            let id = rest.trim_start_matches('/').split('/').next().unwrap_or("");
            return match (request.method.as_str(), id) {
                ("GET", "") => reply(json!({ "create_available": true })),
                ("POST", _) => {
                    state.next += 1;
                    let id = format!("01J{:023}", state.next);
                    let data = body()["data"].as_str().unwrap_or("").to_owned();
                    state.sessions.insert(id.clone(), (data, 1));
                    reply(json!({ "id": id, "sequence_token": "1", "expires_in_ms": 600_000 }))
                }
                _ if state.expired => Some(not_found()),
                _ if state.limited => {
                    let body = json!({ "errcode": "M_LIMIT_EXCEEDED", "error": "slow down" });
                    Some(fake::Reply::Status(429, body.to_string()))
                }
                ("GET", id) => match state.sessions.get(id) {
                    Some((data, token)) => reply(json!({
                        "data": data,
                        "sequence_token": token.to_string(),
                        "expires_in_ms": 600_000,
                    })),
                    None => Some(not_found()),
                },
                (_, id) => {
                    let sent = body();
                    let Some((data, token)) = state.sessions.get_mut(id) else {
                        return Some(not_found());
                    };
                    if sent["sequence_token"] != json!(token.to_string()) {
                        let body = json!({ "errcode": "IO_ELEMENT_MSC4388_CONCURRENT_WRITE", "error": "late" });
                        return Some(fake::Reply::Status(409, body.to_string()));
                    }
                    *data = sent["data"].as_str().unwrap_or("").to_owned();
                    *token += 1;
                    reply(json!({ "sequence_token": token.to_string() }))
                }
            };
        }
        match path {
            "/oauth/register" => reply(json!({ "client_id": "phone" })),
            "/oauth/device" => {
                state.device = url::form_urlencoded::parse(request.body.as_bytes())
                    .find(|(name, _)| name == "scope")
                    .and_then(|(_, scopes)| {
                        let of_a_device =
                            |scope: &str| Some(scope.rsplit_once(":device:")?.1.to_owned());
                        scopes.split(' ').find_map(of_a_device)
                    });
                let page = state.page.clone().unwrap_or(format!("{base}/device"));
                reply(json!({
                    "device_code": "secret-device-code",
                    "user_code": "ABCD-EFGH",
                    "verification_uri": page,
                    "verification_uri_complete": format!("{page}?user_code=ABCD-EFGH"),
                    "expires_in": 600,
                    "interval": 1,
                }))
            }
            "/oauth/token" => match state.approved {
                None => Some(fake::Reply::Status(
                    400,
                    json!({ "error": "authorization_pending" }).to_string(),
                )),
                Some(false) => Some(fake::Reply::Status(
                    400,
                    json!({ "error": "access_denied" }).to_string(),
                )),
                Some(true) => reply(json!({
                    "access_token": "phone-token",
                    "refresh_token": "phone-refresh",
                    "token_type": "Bearer",
                    "expires_in": 300,
                })),
            },
            _ if path.ends_with("/account/whoami") => {
                let first = !std::mem::replace(&mut state.said, true);
                if !first && state.keys_first && !state.keys_refused {
                    let body = json!({ "errcode": "M_LIMIT_EXCEEDED", "error": "slow down" });
                    return Some(fake::Reply::Status(429, body.to_string()));
                }
                if !first && state.then.is_some() {
                    return state.then.clone();
                }
                let device = state.device.as_deref().unwrap_or("PHONE");
                reply(json!({ "user_id": fake::ME, "device_id": device, "is_guest": false }))
            }
            _ if path.ends_with("/keys/upload") && state.keys_first && state.said => {
                state.keys_refused = true;
                let body = json!({ "errcode": "M_INVALID_PARAM", "error": "not your device" });
                Some(fake::Reply::Status(400, body.to_string()))
            }
            // The new device is there once its login was approved.
            _ if path.contains("/devices/") => match state.approved {
                Some(true) => reply(json!({ "device_id": "PHONE" })),
                _ => Some(not_found()),
            },
            _ if path.ends_with("/keys/signatures/upload") => reply(json!({ "failures": {} })),
            _ => None,
        }
    }

    /// A client that logged in by the browser and has the account's signing keys.
    pub(in crate::matrix) async fn client(server: &fake::Server) -> Client {
        client_at(&server.url).await
    }

    /// The same, by the address it has for the server.
    pub(in crate::matrix) async fn client_at(homeserver: &str) -> Client {
        let client = Client::builder()
            .homeserver_url(homeserver)
            .request_config(crate::matrix::requests::config())
            .build()
            .await
            .unwrap();
        client
            .restore_session(AuthSession::OAuth(Box::new(OAuthSession {
                client_id: ClientId::new("rat".to_owned()),
                user: UserSession {
                    meta: SessionMeta {
                        user_id: fake::ME.try_into().unwrap(),
                        device_id: "RAT".into(),
                    },
                    tokens: SessionTokens {
                        access_token: "token".into(),
                        refresh_token: None,
                    },
                },
            })))
            .await
            .unwrap();
        client
            .encryption()
            .bootstrap_cross_signing(None)
            .await
            .unwrap();
        client
    }

    const LONG: Duration = Duration::from_secs(60);

    async fn step(shown: &mut MatrixEventRx, request: u64) -> GrantStep {
        tokio::time::timeout(LONG, async {
            loop {
                if let MatrixEvent::Devices(DevicesEvent::Grant { request: of, step }) =
                    shown.recv().await.expect("events closed")
                {
                    assert_eq!(of, request, "a step of another exchange: {step:?}");
                    return step;
                }
            }
        })
        .await
        .expect("no step came")
    }

    async fn code(shown: &mut MatrixEventRx, request: u64) -> Vec<u8> {
        match step(shown, request).await {
            GrantStep::Code(data) => data.0,
            other => panic!("not a code: {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_that_scans_the_code_is_let_in_and_gets_the_keys() {
        let (server, state) = server().await;
        let client = client(&server).await;
        let (events, mut shown) = matrix_event_channel();
        let mut devices = Devices::new(client.clone(), events);
        devices.handle(DevicesCmd::Grant { request: 1 });
        let data = code(&mut shown, 1).await;
        let (mut phone, login) = scan(&data, &server.url);
        assert_eq!(step(&mut shown, 1).await, GrantStep::Scanned);
        let Some(Shows::Digits(digits)) = phone.recv().await else {
            panic!("the phone shows no digits");
        };
        // Digits for an exchange that is over do nothing.
        devices.handle(DevicesCmd::GrantDigits {
            request: 7,
            digits: (digits + 1) % 100,
        });
        devices.handle(DevicesCmd::GrantDigits { request: 1, digits });
        assert_eq!(
            step(&mut shown, 1).await,
            GrantStep::Approve {
                address: format!("{}/device?user_code=ABCD-EFGH", server.url),
                at_login_server: true,
            }
        );
        // The phone has gone on already, and waits for the approval, however long that
        // takes and wherever it is given.
        assert_eq!(
            phone.recv().await,
            Some(Shows::UserCode("ABCD-EFGH".to_owned()))
        );
        state.lock().unwrap().approved = Some(true);
        let mut last = step(&mut shown, 1).await;
        // (The two come close together; the SDK keeps the latest only.)
        if last == GrantStep::Keys {
            last = step(&mut shown, 1).await;
        }
        assert_eq!(last, GrantStep::Done);
        let phone = tokio::time::timeout(LONG, login)
            .await
            .expect("the phone waits on")
            .unwrap()
            .expect("the phone is logged in");
        let keys = phone.encryption().cross_signing_status().await.unwrap();
        assert!(keys.is_complete(), "the phone lacks keys: {keys:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn wrong_digits_end_it_and_let_nobody_in() {
        let (server, _state) = server().await;
        let client = client(&server).await;
        let (events, mut shown) = matrix_event_channel();
        let mut devices = Devices::new(client, events);
        devices.handle(DevicesCmd::Grant { request: 1 });
        let data = code(&mut shown, 1).await;
        let (mut phone, login) = scan(&data, &server.url);
        assert_eq!(step(&mut shown, 1).await, GrantStep::Scanned);
        let Some(Shows::Digits(digits)) = phone.recv().await else {
            panic!("the phone shows no digits");
        };
        devices.handle(DevicesCmd::GrantDigits {
            request: 1,
            digits: (digits + 1) % 100,
        });
        assert_eq!(
            step(&mut shown, 1).await,
            GrantStep::Ended(GrantEnd::WrongDigits)
        );
        login.abort();
        // Nothing was asked of the login server.
        assert!(
            !server
                .requests()
                .iter()
                .any(|request| request.path == "/oauth/token")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_login_refused_on_the_page_is_told_as_that() {
        let (server, state) = server().await;
        state.lock().unwrap().approved = Some(false);
        // (The page of a stranger, which the user is warned of.)
        state.lock().unwrap().page = Some("https://login.example.net/device".to_owned());
        let client = client(&server).await;
        let (events, mut shown) = matrix_event_channel();
        let mut devices = Devices::new(client, events);
        devices.handle(DevicesCmd::Grant { request: 1 });
        let data = code(&mut shown, 1).await;
        let (mut phone, login) = scan(&data, &server.url);
        assert_eq!(step(&mut shown, 1).await, GrantStep::Scanned);
        let Some(Shows::Digits(digits)) = phone.recv().await else {
            panic!("the phone shows no digits");
        };
        devices.handle(DevicesCmd::GrantDigits { request: 1, digits });
        assert_eq!(
            step(&mut shown, 1).await,
            GrantStep::Approve {
                address: "https://login.example.net/device?user_code=ABCD-EFGH".to_owned(),
                at_login_server: false,
            }
        );
        assert_eq!(
            step(&mut shown, 1).await,
            GrantStep::Ended(GrantEnd::NotApproved)
        );
        assert!(login.await.unwrap().is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_that_is_not_safe_to_open_is_never_shown() {
        let (server, state) = server().await;
        state.lock().unwrap().page = Some("http://login.example.net/device".to_owned());
        let client = client(&server).await;
        let (events, mut shown) = matrix_event_channel();
        let mut devices = Devices::new(client, events);
        devices.handle(DevicesCmd::Grant { request: 1 });
        let data = code(&mut shown, 1).await;
        let (mut phone, login) = scan(&data, &server.url);
        assert_eq!(step(&mut shown, 1).await, GrantStep::Scanned);
        let Some(Shows::Digits(digits)) = phone.recv().await else {
            panic!("the phone shows no digits");
        };
        devices.handle(DevicesCmd::GrantDigits { request: 1, digits });
        assert_eq!(
            step(&mut shown, 1).await,
            GrantStep::Ended(GrantEnd::BadAddress)
        );
        login.abort();
    }

    #[test]
    fn only_the_same_scheme_host_and_port_are_the_login_server() {
        let same = |url: &str, server: &str| {
            same_server(&Url::parse(url).unwrap(), &Url::parse(server).unwrap())
        };
        assert!(same(
            "https://login.example.org/link?code=AB",
            "https://login.example.org/"
        ));
        assert!(same(
            "https://login.example.org:443/link",
            "https://login.example.org/"
        ));
        assert!(same(
            "http://127.0.0.1:6169/device",
            "http://127.0.0.1:6169/oauth"
        ));
        for (url, server) in [
            (
                "https://login.example.org:8443/link",
                "https://login.example.org/",
            ),
            (
                "http://login.example.org/link",
                "https://login.example.org/",
            ),
            ("https://example.org/link", "https://login.example.org/"),
            ("http://127.0.0.1:9999/device", "http://127.0.0.1:6169/"),
            ("data:text/html,a", "data:text/html,a"),
        ] {
            assert!(!same(url, server), "{url} taken for {server}");
        }
    }

    #[test]
    fn an_approval_address_is_https_or_on_this_machine_and_says_where_it_goes() {
        let shown = |text: &str| approval_address(&Url::parse(text).unwrap(), false);
        assert_eq!(
            shown("https://account.example.org/link?code=AB").as_deref(),
            Some("https://account.example.org/link?code=AB")
        );
        assert!(shown("http://localhost:6167/_tuwunel/oidc/device").is_some());
        assert!(shown("http://127.0.0.1:6167/").is_some());
        assert_eq!(shown("http://account.example.org/link"), None);
        assert_eq!(shown("http://192.0.2.7/link"), None);
        assert_eq!(shown("javascript:alert(1)"), None);
        assert_eq!(shown("file:///etc/passwd"), None);
        assert_eq!(shown("https://account.example.org@example.net/"), None);
        assert_eq!(
            shown(&format!("https://example.org/{}", "a".repeat(ADDRESS_MAX))),
            None
        );
        // For a homeserver on plain http: that as well, and nothing else.
        let shown = |text: &str| approval_address(&Url::parse(text).unwrap(), true);
        assert!(shown("http://192.0.2.7/link").is_some());
        assert!(shown("https://account.example.org/link").is_some());
        assert_eq!(shown("http://account.example.org@example.net/"), None);
        assert_eq!(shown("file:///etc/passwd"), None);
        assert_eq!(shown("smb://example.net/link"), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_code_nobody_scans_expires() {
        let (server, state) = server().await;
        let client = client(&server).await;
        // The server says so.
        let (events, mut shown) = matrix_event_channel();
        let mut devices = Devices::new(client.clone(), events);
        devices.handle(DevicesCmd::Grant { request: 1 });
        code(&mut shown, 1).await;
        state.lock().unwrap().expired = true;
        assert_eq!(
            step(&mut shown, 1).await,
            GrantStep::Ended(GrantEnd::Expired)
        );
        // One that never says so.
        state.lock().unwrap().expired = false;
        devices.set_patience(Duration::from_millis(300));
        devices.handle(DevicesCmd::Grant { request: 2 });
        code(&mut shown, 2).await;
        assert_eq!(
            step(&mut shown, 2).await,
            GrantStep::Ended(GrantEnd::Expired)
        );
    }

    /// As Continuwuity answers a code that is shown for longer than its limit of requests
    /// lasts. The client has the app's own patience: one more try.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_with_too_many_requests_ends_it_and_is_named() {
        let (server, state) = server().await;
        let client = client(&server).await;
        let (events, mut shown) = matrix_event_channel();
        let mut devices = Devices::new(client, events);
        devices.handle(DevicesCmd::Grant { request: 1 });
        code(&mut shown, 1).await;
        state.lock().unwrap().limited = true;
        assert_eq!(
            step(&mut shown, 1).await,
            GrantStep::Ended(GrantEnd::TooManyRequests)
        );
        // It was not the code: the next one works.
        state.lock().unwrap().limited = false;
        devices.handle(DevicesCmd::Grant { request: 2 });
        let data = code(&mut shown, 2).await;
        let (_phone, login) = scan(&data, &server.url);
        assert_eq!(step(&mut shown, 2).await, GrantStep::Scanned);
        login.abort();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancelling_drops_the_exchange_and_a_new_one_ends_the_old() {
        let (server, state) = server().await;
        let client = client(&server).await;
        let (events, mut shown) = matrix_event_channel();
        let mut devices = Devices::new(client, events);
        devices.handle(DevicesCmd::Grant { request: 1 });
        code(&mut shown, 1).await;
        devices.handle(DevicesCmd::Grant { request: 2 });
        // (`step` fails on a step of the first.)
        code(&mut shown, 2).await;
        // An old number stops nothing.
        devices.handle(DevicesCmd::GrantCancel { request: 1 });
        assert!(devices.is_granting());
        devices.handle(DevicesCmd::GrantCancel { request: 2 });
        assert!(!devices.is_granting());
        // Neither asks the server any more: the SDK looks for the other device every
        // second. (What was on its way may still arrive.)
        tokio::time::sleep(Duration::from_millis(300)).await;
        let asked = server.requests().len();
        state.lock().unwrap().expired = true;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(server.requests().len(), asked);
        assert!(shown.try_recv().is_err(), "a step after the end");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_login_that_cannot_add_a_device_is_told_why() {
        let (server, state) = server().await;
        assert_eq!(
            support(&client(&server).await, LONG).await,
            GrantSupport::Offered
        );
        // With a password: the browser would help here.
        let by_password = fake::client(&server).await;
        assert_eq!(
            support(&by_password, LONG).await,
            GrantSupport::NeedsBrowserLogin
        );
        let (_digits, typed) = unbounded_channel();
        assert_eq!(
            run(&by_password, typed, LONG, LONG, |_| ()).await,
            GrantStep::Ended(GrantEnd::NeedsBrowserLogin)
        );
        // Not where the login server has no such thing, however the login was.
        state.lock().unwrap().no_device_grant = true;
        for client in [client(&server).await, fake::client(&server).await] {
            assert_eq!(support(&client, LONG).await, GrantSupport::NotOffered);
        }
        // Nor where there is no login server at all.
        let plain = fake::Server::answering(
            json!({}),
            Box::new(|request| {
                let body = json!({ "errcode": "M_UNRECOGNIZED", "error": "no such thing" });
                request
                    .path
                    .contains("auth_metadata")
                    .then(|| fake::Reply::Status(404, body.to_string()))
            }),
        )
        .await;
        assert_eq!(
            support(&fake::client(&plain).await, LONG).await,
            GrantSupport::NotOffered
        );
        // A server that says nothing is not one that refuses.
        let quiet = fake::Server::answering(
            json!({}),
            Box::new(|request| {
                request
                    .path
                    .contains("auth_metadata")
                    .then_some(fake::Reply::Never)
            }),
        )
        .await;
        assert_eq!(
            support(&fake::client(&quiet).await, Duration::from_millis(300)).await,
            GrantSupport::Unknown
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_without_the_signing_keys_has_none_to_give() {
        let (server, _state) = server().await;
        let with_keys = client(&server).await;
        drop(with_keys);
        let bare = Client::builder()
            .homeserver_url(&server.url)
            .build()
            .await
            .unwrap();
        bare.restore_session(AuthSession::OAuth(Box::new(OAuthSession {
            client_id: ClientId::new("rat".to_owned()),
            user: UserSession {
                meta: SessionMeta {
                    user_id: fake::ME.try_into().unwrap(),
                    device_id: "BARE".into(),
                },
                tokens: SessionTokens {
                    access_token: "token".into(),
                    refresh_token: None,
                },
            },
        })))
        .await
        .unwrap();
        let (_digits, typed) = unbounded_channel();
        assert_eq!(
            run(&bare, typed, LONG, LONG, |step| panic!("a step: {step:?}")).await,
            GrantStep::Ended(GrantEnd::NoKeys)
        );
    }
}

/// Against a homeserver with a login server of its own.
///
/// Start one with `scripts/dev-homeserver.sh tuwunel-oidc` or `continuwuity-oauth`; then
/// `cargo test grant::on_a_server -- --ignored --nocapture --test-threads=1`. Every test
/// makes its own account; on a server without OAuth, or that gives an address for it where
/// nothing answers, each says that it was skipped.
#[cfg(all(test, not(target_family = "wasm")))]
mod on_a_server {
    use std::collections::BTreeMap;

    use matrix_sdk::config::SyncSettings;
    use matrix_sdk::reqwest::{self, Method, header};
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

    use super::scanner::{Shows, scan};
    use super::*;
    use crate::matrix::recovery::tests::{log_out, plain_login, set_up_here};
    use crate::matrix::testing::{
        Listen, News, first_device, homeserver, new_account, trace, wait_for, worker_paths,
    };
    use crate::matrix::{
        DevicesCmd, DevicesEvent, Identity, MatrixCmd, MatrixEvent, MatrixEventRx, MatrixHandle,
        SessionTrust, spawn,
    };

    mod login_here;
    mod not_kept;
    mod set_up;

    const LONG: Duration = Duration::from_secs(60);

    /// As much of a browser as the login pages need: it follows redirects, keeps
    /// cookies, fills in the login form and presses "Approve".
    struct Browser {
        name: String,
        password: String,
        http: reqwest::Client,
        cookies: BTreeMap<String, String>,
    }

    impl Browser {
        fn new(name: &str, password: &str) -> Self {
            Self {
                name: name.to_owned(),
                password: password.to_owned(),
                http: reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(LONG)
                    .build()
                    .expect("a browser"),
                cookies: BTreeMap::new(),
            }
        }

        /// Opens `address` and goes on until a page asks for nothing more. Returns that
        /// page.
        async fn visit(&mut self, address: &str) -> String {
            let mut method = Method::GET;
            let mut at = Url::parse(address).expect("an address");
            let mut body = None;
            for _ in 0..15 {
                let cookies = self
                    .cookies
                    .iter()
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                let mut request = self.http.request(method, at.clone());
                if !cookies.is_empty() {
                    request = request.header(header::COOKIE, cookies);
                }
                if let Some(body) = body.take() {
                    // What a browser says of a form it sends from the server's own page:
                    // Continuwuity takes no other.
                    request = request
                        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                        .header("Sec-Fetch-Site", "same-origin")
                        .header("Sec-Fetch-Mode", "navigate")
                        .header("Sec-Fetch-Dest", "document")
                        .body::<String>(body);
                }
                let answer = request.send().await.expect("a page");
                for cookie in answer.headers().get_all(header::SET_COOKIE) {
                    let cookie = cookie.to_str().expect("a cookie of letters");
                    let pair = cookie.split(';').next().unwrap_or("");
                    if let Some((name, value)) = pair.split_once('=') {
                        self.cookies
                            .insert(name.trim().to_owned(), value.trim().to_owned());
                    }
                }
                let status = answer.status();
                method = Method::GET;
                if status.is_redirection() {
                    let to = answer
                        .headers()
                        .get(header::LOCATION)
                        .and_then(|to| to.to_str().ok())
                        .expect("where the redirect goes");
                    at = at.join(to).expect("an address");
                    continue;
                }
                let page = answer.text().await.expect("a page of text");
                assert!(status.is_success(), "{status} at {}: {page}", at.path());
                if let Some((to, fields)) = filled_in(&page, &self.name, &self.password) {
                    at = at.join(&to).expect("an address");
                    method = Method::POST;
                    let mut form = url::form_urlencoded::Serializer::new(String::new());
                    form.extend_pairs(fields);
                    body = Some(form.finish());
                } else if let Some(link) = tags(&page, "a")
                    .find(|tag| attribute(tag, "class").as_deref() == Some("auth-continue-link"))
                {
                    let to = attribute(link, "href").expect("where the link goes");
                    at = at.join(&to).expect("an address");
                } else if let Some(to) = refreshed(&page) {
                    at = at.join(&to).expect("an address");
                } else {
                    return page;
                }
            }
            panic!("the login pages go round in circles, last at {}", at.path());
        }
    }

    /// Where the page goes by itself: back to an app on this machine.
    fn refreshed(page: &str) -> Option<String> {
        tags(page, "meta")
            .find(|tag| attribute(tag, "http-equiv").as_deref() == Some("refresh"))
            .and_then(|tag| attribute(tag, "content"))
            .and_then(|content| Some(content.split_once("URL=")?.1.to_owned()))
    }

    /// The opening tags of that name, up to their `>`.
    fn tags<'a>(page: &'a str, name: &str) -> impl Iterator<Item = &'a str> + use<'a> {
        let open = format!("<{name}");
        let mut rest = page;
        std::iter::from_fn(move || {
            loop {
                let (_, after) = rest.split_once(open.as_str())?;
                rest = after;
                if after.starts_with([' ', '\n', '\t', '>']) {
                    return Some(after.split('>').next().unwrap_or(after));
                }
            }
        })
    }

    /// An attribute of an opening tag, unescaped.
    fn attribute(tag: &str, name: &str) -> Option<String> {
        let (_, value) = tag.split_once(&format!(" {name}=\""))?;
        let value = value.split('"').next()?;
        Some(
            value
                .replace("&quot;", "\"")
                .replace("&#39;", "'")
                .replace("&#x27;", "'")
                .replace("&#x2F;", "/")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&"),
        )
    }

    /// The form of the page that logs in or approves, filled in: where it goes and with
    /// what.
    fn filled_in(
        page: &str,
        user: &str,
        password: &str,
    ) -> Option<(String, Vec<(String, String)>)> {
        page.split("<form").skip(1).find_map(|form| {
            let form = form.split("</form>").next()?;
            let open = format!(" {}", form.split('>').next()?.trim_start());
            // Without an address a form goes back to its own page.
            let to = attribute(&open, "action").unwrap_or_default();
            let mut fields = Vec::new();
            // Continuwuity's button for a new identity, with nothing else to say what it is.
            let resets = tags(form, "button")
                .any(|tag| attribute(tag, "class").as_deref() == Some("slowdown"));
            let (mut logs_in, mut registers, mut approves) = (false, false, resets);
            for tag in tags(form, "input") {
                let Some(name) = attribute(tag, "name") else {
                    continue;
                };
                let given = attribute(tag, "value").unwrap_or_default();
                registers |= name == "mode" && given == "register";
                approves |= name == "stage" && given == "confirm";
                approves |= name == "action" && given == "org.matrix.cross_signing_reset";
                let value = match name.as_str() {
                    "username" | "identifier" => user.to_owned(),
                    "password" => {
                        logs_in = true;
                        password.to_owned()
                    }
                    _ => given,
                };
                fields.push((name, value));
            }
            let approve = tags(form, "button").any(|tag| {
                attribute(tag, "name").as_deref() == Some("action")
                    && attribute(tag, "value").as_deref() == Some("approve")
            });
            if approve {
                fields.push(("action".to_owned(), "approve".to_owned()));
            }
            ((logs_in || approve || approves) && !registers).then_some((to, fields))
        })
    }

    /// The pages as Tuwunel 2.1 has them: what is sent back. (Not a test against a
    /// server: this one runs with the others.)
    #[test]
    fn the_test_browser_fills_in_the_login_and_the_approval() {
        let login = r#"<main><h1>Sign in</h1><form class="auth-form" method="POST" action="/_tuwunel/oidc/native">
            <input type="hidden" name="user_code" value="AB&amp;CD">
            <input type="hidden" name="mode" value="login">
            <input id="auth-username" type="text" name="username" autocomplete="username" autofocus required>
            <input id="auth-password" type="password" name="password" required>
            <button type="submit">Sign in</button></form></main>"#;
        let pairs = |fields: &[(&str, &str)]| {
            fields
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            filled_in(login, "alice", "secret"),
            Some((
                "/_tuwunel/oidc/native".to_owned(),
                pairs(&[
                    ("user_code", "AB&CD"),
                    ("mode", "login"),
                    ("username", "alice"),
                    ("password", "secret"),
                ])
            ))
        );
        let approval = r#"<form method="POST" action="/_tuwunel/oidc/device_callback">
            <input type="hidden" name="user_code" value="ABCDEFGH">
            <input type="hidden" name="loginToken" value="tok">
            <button type="submit" name="action" value="approve" class="primary">Approve</button>
            <button type="submit" name="action" value="deny" class="danger">Deny</button></form>"#;
        assert_eq!(
            filled_in(approval, "alice", "secret"),
            Some((
                "/_tuwunel/oidc/device_callback".to_owned(),
                pairs(&[
                    ("user_code", "ABCDEFGH"),
                    ("loginToken", "tok"),
                    ("action", "approve"),
                ])
            ))
        );
        assert_eq!(
            filled_in("<h1>Device approved</h1>", "alice", "secret"),
            None
        );
        let reset = r#"<form method="POST" action="/_tuwunel/oidc/account_callback">
            <input type="hidden" name="action" value="org.matrix.cross_signing_reset">
            <input type="hidden" name="loginToken" value="tok">
            <button type="submit" class="danger">Reset cross-signing</button></form>"#;
        assert_eq!(
            filled_in(reset, "alice", "secret"),
            Some((
                "/_tuwunel/oidc/account_callback".to_owned(),
                pairs(&[
                    ("action", "org.matrix.cross_signing_reset"),
                    ("loginToken", "tok"),
                ])
            ))
        );
        let back = r#"<head><meta charset="UTF-8">
            <meta http-equiv="refresh" content="0; URL=http://127.0.0.1:2099/?code=a&amp;state=b">"#;
        assert_eq!(
            refreshed(back).as_deref(),
            Some("http://127.0.0.1:2099/?code=a&state=b")
        );
        assert_eq!(refreshed(login), None);
    }

    /// The same for the pages of Continuwuity 26.11.
    #[test]
    fn the_test_browser_fills_in_continuwuitys_pages() {
        let login = r#"<div class="panel narrow"><h1>Log in to continue</h1>
            <form method="post">
                <p><label for="identifier">Username or email address</label>
                <input type="text" id="identifier" name="identifier" autocomplete="username"></p>
                <p><label for="password">Password</label>
                <input type="password" id="password" name="password" autocomplete="current-password"></p>
                <button type="submit">Log in</button>
            </form></div>"#;
        assert_eq!(
            filled_in(login, "alice", "secret"),
            Some((
                String::new(),
                vec![
                    ("identifier".to_owned(), "alice".to_owned()),
                    ("password".to_owned(), "secret".to_owned()),
                ]
            ))
        );
        let approval = r#"<h1>Authorize matrix-rat</h1><form method="post">
            <input type="hidden" name="stage" value="confirm">
            <input type="hidden" name="device_code" value="abc">
            <button type="submit">Continue</button></form>"#;
        assert_eq!(
            filled_in(approval, "alice", "secret"),
            Some((
                String::new(),
                vec![
                    ("stage".to_owned(), "confirm".to_owned()),
                    ("device_code".to_owned(), "abc".to_owned()),
                ]
            ))
        );
        // A form that asks for the code by hand: the code was wrong or is over.
        let again = r#"<form method="post"><input type="text" id="user_code" name="user_code">
            <input type="hidden" name="stage" value="lookup">
            <button type="submit">Continue</button></form>"#;
        assert_eq!(filled_in(again, "alice", "secret"), None);
        let reset = r#"<form method="post">
            <button type="submit" class="slowdown">I understand, begin the reset process</button>
            </form>"#;
        assert_eq!(
            filled_in(reset, "alice", "secret"),
            Some((String::new(), Vec::new()))
        );
        // Where a form without an address goes.
        let page = Url::parse("http://localhost:1/grant/device_code?user_code=123456").unwrap();
        assert_eq!(page.join("").unwrap(), page);
    }

    /// Whether the server logs in by the browser, at an address that is its own; says so
    /// if not.
    async fn offers_oauth() -> bool {
        let client = Client::builder()
            .homeserver_url(homeserver())
            .build()
            .await
            .expect("client");
        match client.oauth().server_metadata().await {
            Ok(login) => {
                let home = Url::parse(&homeserver()).expect("an address");
                // The test servers call this machine `localhost`, the tests by its number.
                let reached = login.issuer.scheme() == home.scheme()
                    && login.issuer.port_or_known_default() == home.port_or_known_default();
                if !reached {
                    eprintln!(
                        "SKIPPED: this server gives another address for the login by the \
                         browser (OAuth); start `scripts/dev-homeserver.sh \
                         continuwuity-oauth` for this test"
                    );
                }
                reached
            }
            Err(err) if err.is_not_supported() => {
                eprintln!(
                    "SKIPPED: this server has no login by the browser (OAuth); start \
                     `scripts/dev-homeserver.sh tuwunel-oidc` for this test"
                );
                false
            }
            Err(err) => panic!("the server did not say how it logs in: {err}"),
        }
    }

    /// A worker logged in by the browser on a new account, which has no keys yet; and that
    /// account.
    async fn without_keys(
        prefix: &str,
    ) -> (
        String,
        String,
        std::path::PathBuf,
        MatrixHandle,
        MatrixEventRx,
    ) {
        let (name, password) = new_account(prefix).await;
        let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
        let (a, mut events) = spawn(worker_paths(&root, "a"));
        a.send(MatrixCmd::LoginBrowser {
            homeserver: homeserver(),
        });
        let mut address = None;
        wait_for(&mut events, "the login page's address", |e| {
            if let MatrixEvent::BrowserLoginUrl(url) = e {
                address = Some(url.clone());
            }
            address.is_some()
        })
        .await;
        Browser::new(&name, &password)
            .visit(&address.expect("an address"))
            .await;
        wait_for(
            &mut events,
            "the login, without an identity yet",
            |e| matches!(e, MatrixEvent::Security(s) if s.identity == Identity::Missing),
        )
        .await;
        (name, password, root, a, events)
    }

    /// The same, and it has set up the account's keys and backup.
    async fn by_the_browser(
        prefix: &str,
    ) -> (
        String,
        String,
        std::path::PathBuf,
        MatrixHandle,
        MatrixEventRx,
    ) {
        let (name, password, root, a, mut events) = without_keys(prefix).await;
        set_up_here(&a, &mut events, &password).await;
        (name, password, root, a, events)
    }

    /// The next step of the exchange `request`.
    async fn step(events: &mut impl Listen, request: u64) -> GrantStep {
        let mut next = None;
        wait_for(events, "the next step", |e| {
            if let MatrixEvent::Devices(DevicesEvent::Grant { request: of, step }) = e
                && *of == request
            {
                next = Some(step.clone());
            }
            next.is_some()
        })
        .await;
        next.expect("a step")
    }

    async fn code(a: &MatrixHandle, events: &mut impl Listen, request: u64) -> Vec<u8> {
        a.send(MatrixCmd::Devices(DevicesCmd::Grant { request }));
        match step(events, request).await {
            GrantStep::Code(data) => {
                eprintln!("a code of {} bytes", data.0.len());
                data.0
            }
            other => panic!("not a code: {other:?}"),
        }
    }

    async fn digits(phone: &mut tokio::sync::mpsc::UnboundedReceiver<Shows>) -> u8 {
        match tokio::time::timeout(LONG, phone.recv()).await {
            Ok(Some(Shows::Digits(digits))) => digits,
            other => panic!("no digits on the phone: {other:?}"),
        }
    }

    /// A login by the browser is still one after a restart of the app: its tokens are
    /// renewed at the account service, and it can add a device. (Up to 1.8 it was saved as
    /// a login with a password.)
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_login_by_the_browser_is_still_one_after_a_restart() {
        trace();
        if !offers_oauth().await {
            return;
        }
        let (_, _, root, mut a, mut events) = by_the_browser("ratoauth").await;
        for run in ["the first run", "after a restart"] {
            if run == "after a restart" {
                a.send(MatrixCmd::Shutdown);
                while events.recv().await.is_some() {}
                let (again, new_events) = spawn(worker_paths(&root, "a"));
                (a, events) = (again, new_events);
                wait_for(
                    &mut events,
                    "the session",
                    |e| matches!(e, MatrixEvent::Security(s) if s.identity != Identity::Unknown),
                )
                .await;
            }
            a.send(MatrixCmd::Devices(DevicesCmd::GrantSupport { request: 1 }));
            wait_for(&mut events, "what the server offers", |e| match e {
                MatrixEvent::Devices(DevicesEvent::GrantSupport { support, .. }) => {
                    assert_eq!(*support, GrantSupport::Offered, "{run}");
                    true
                }
                _ => false,
            })
            .await;
        }
        log_out(a, events).await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// The whole way: this device logged in by the browser; a new one scans the code, is
    /// approved on the server's page, and is then logged in, verified by its own look and
    /// in this device's list, has the signing keys and reads a message older than itself.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_device_is_added_with_a_qr_code() {
        trace();
        if !offers_oauth().await {
            return;
        }
        let (name, password, root, a, mut events) = by_the_browser("ratqr").await;
        a.send(MatrixCmd::Devices(DevicesCmd::GrantSupport { request: 1 }));
        wait_for(&mut events, "that the server offers it", |e| match e {
            MatrixEvent::Devices(DevicesEvent::GrantSupport { support, .. }) => {
                assert_eq!(*support, GrantSupport::Offered);
                true
            }
            _ => false,
        })
        .await;

        // The message from before: its key goes to this device, and to the backup.
        let writer = plain_login(&name, &password).await;
        let room = {
            use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
            use matrix_sdk::ruma::events::InitialStateEvent;
            use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
            let mut create = CreateRoom::new();
            create.initial_state = vec![
                InitialStateEvent::with_empty_state_key(
                    RoomEncryptionEventContent::with_recommended_defaults(),
                )
                .to_raw_any(),
            ];
            writer.create_room(create).await.expect("room")
        };
        let sent = room
            .send(RoomMessageEventContent::text_plain("older than the phone"))
            .await
            .expect("send")
            .response
            .event_id;

        let watch = MatrixCmd::Devices(DevicesCmd::Watch(Some(1)));
        let mut news = News::of(&a, &mut events, watch);
        let data = code(&a, &mut news, 2).await;
        let (mut phone, login) = scan(&data, &homeserver());
        assert_eq!(step(&mut news, 2).await, GrantStep::Scanned);
        a.send(MatrixCmd::Devices(DevicesCmd::GrantDigits {
            request: 2,
            digits: digits(&mut phone).await,
        }));
        let GrantStep::Approve {
            address,
            at_login_server,
        } = step(&mut news, 2).await
        else {
            panic!("nothing to approve");
        };
        assert!(at_login_server, "the page is said to be somewhere else");
        // Another browser than the one of the first login: it has to log in there.
        let page = Browser::new(&name, &password).visit(&address).await;
        let mut last = step(&mut news, 2).await;
        if last == GrantStep::Keys {
            last = step(&mut news, 2).await;
        }
        assert_eq!(last, GrantStep::Done, "the last page was: {page}");
        let phone = tokio::time::timeout(LONG, login)
            .await
            .expect("the phone waits on")
            .expect("the phone's task")
            .expect("the phone is logged in");
        let id = phone.device_id().expect("a device").to_string();

        // The list came anew, with the phone in it.
        wait_for(&mut news, "the phone in the list, verified", |e| {
            matches!(e, MatrixEvent::Devices(DevicesEvent::List { list: Ok(now), .. })
                if now.sessions.iter().any(|session| session.device_id == id
                    && session.trust == SessionTrust::Verified))
        })
        .await;
        let keys = phone.encryption().cross_signing_status().await;
        assert!(
            keys.as_ref().is_some_and(|keys| keys.is_complete()),
            "{keys:?}"
        );
        phone
            .sync_once(SyncSettings::default())
            .await
            .expect("the phone's sync");
        let own = phone
            .encryption()
            .get_own_device()
            .await
            .expect("the phone's store")
            .expect("the phone's own device");
        assert!(own.is_cross_signed_by_owner(), "the phone is not verified");
        let read = tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let _ = phone
                    .encryption()
                    .backups()
                    .download_room_keys_for_room(room.room_id())
                    .await;
                if let Some(room) = phone.get_room(room.room_id())
                    && let Ok(event) = room.event(&sent, None).await
                    && event.encryption_info().is_some()
                {
                    return event;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .expect("the phone never read the older message");
        let text = read.raw().json().get();
        assert!(text.contains("older than the phone"), "{text}");

        let _ = room.leave().await;
        let _ = phone.logout().await;
        let _ = writer.logout().await;
        log_out(a, events).await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// Cancelled with nobody there, cancelled after the scan, and wrong digits: nobody is
    /// let in, and the next code works on its own.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_qr_code_that_is_cancelled_or_answered_wrongly_adds_no_device() {
        trace();
        if !offers_oauth().await {
            return;
        }
        let (name, password, root, a, mut events) = by_the_browser("ratqrno").await;
        code(&a, &mut events, 1).await;
        a.send(MatrixCmd::Devices(DevicesCmd::GrantCancel { request: 1 }));

        let data = code(&a, &mut events, 2).await;
        let (mut phone, login) = scan(&data, &homeserver());
        assert_eq!(step(&mut events, 2).await, GrantStep::Scanned);
        digits(&mut phone).await;
        a.send(MatrixCmd::Devices(DevicesCmd::GrantCancel { request: 2 }));
        login.abort();

        let data = code(&a, &mut events, 3).await;
        let (mut phone, login) = scan(&data, &homeserver());
        assert_eq!(step(&mut events, 3).await, GrantStep::Scanned);
        let shown = digits(&mut phone).await;
        a.send(MatrixCmd::Devices(DevicesCmd::GrantDigits {
            request: 3,
            digits: (shown + 1) % 100,
        }));
        assert_eq!(
            step(&mut events, 3).await,
            GrantStep::Ended(GrantEnd::WrongDigits)
        );
        login.abort();

        // This device and the one that looks: no more.
        let looks = plain_login(&name, &password).await;
        let there = looks.devices().await.expect("the devices").devices;
        assert_eq!(there.len(), 2, "a device came in");
        let _ = looks.logout().await;
        log_out(a, events).await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// A session that logged in with a password is told that it needs the browser's
    /// login, before and after it tries.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_password_session_is_told_why_it_cannot_add_a_device() {
        trace();
        if !offers_oauth().await {
            return;
        }
        let (name, password) = new_account("ratqrpw").await;
        let root = std::env::temp_dir().join(format!("matrix-rat-{name}"));
        let (a, mut events) = first_device(&root, &name, &password).await;
        a.send(MatrixCmd::Devices(DevicesCmd::GrantSupport { request: 1 }));
        wait_for(&mut events, "why it cannot", |e| match e {
            MatrixEvent::Devices(DevicesEvent::GrantSupport { support, .. }) => {
                assert_eq!(*support, GrantSupport::NeedsBrowserLogin);
                true
            }
            _ => false,
        })
        .await;
        a.send(MatrixCmd::Devices(DevicesCmd::Grant { request: 2 }));
        assert_eq!(
            step(&mut events, 2).await,
            GrantStep::Ended(GrantEnd::NeedsBrowserLogin)
        );
        log_out(a, events).await;
        let _ = std::fs::remove_dir_all(root);
    }
}
