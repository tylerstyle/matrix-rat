//! Notifications while the browser app is closed: what the account's server offers, and
//! this device's pusher on the homeserver ([`crate::push`] holds what the browser and the
//! gateway agree on). The app asks only in the browser; the terminal never does.
//!
//! The server's address, the gateway's, the push service's endpoint and the keys stay
//! out of logs and `Debug` output: a log line says what was done and the kind of a
//! failure ([`crate::logsafe`]).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use matrix_sdk::reqwest::{StatusCode, header};
use matrix_sdk::{Client, SendOutsideWasm};
use url::Url;

use super::MatrixEvent;
use super::answer::answer;
use crate::push::{Gateway, MAX_WELL_KNOWN, Offer, Subscription, pusher, pusher_ids};
use crate::rt::{self, JoinSet};

/// How long the server's `/.well-known/matrix/client` is waited for.
const ASK_TIME: Duration = Duration::from_secs(15);
/// How long setting or removing the pusher is waited for.
const SET_TIME: Duration = Duration::from_secs(20);
/// How long a logout waits for the pusher's removal: it goes on without it (the gateway
/// then hears from the push service that the subscription is gone, and the homeserver
/// drops the pusher).
const LOGOUT_TIME: Duration = Duration::from_secs(5);

// ----- what the UI sees ---------------------------------------------------------------

pub enum PushCmd {
    /// Ask the account's server whether it offers push for this app.
    Discover { request: u64 },
    /// Set this device's pusher, for this browser's subscription.
    Register {
        request: u64,
        gateway: Gateway,
        subscription: Subscription,
        /// The browser's language (cleaned by [`crate::push::lang_tag`]).
        lang: String,
    },
    /// Remove this device's pusher: the one with this key, else the one set in this
    /// session (if any).
    Unregister {
        request: u64,
        pushkey: Option<String>,
    },
}

/// Never prints the gateway, the subscription or the key.
impl std::fmt::Debug for PushCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Discover { request } => write!(f, "Discover(request {request})"),
            Self::Register { request, .. } => write!(f, "Register(request {request})"),
            Self::Unregister { request, pushkey } => write!(
                f,
                "Unregister(request {request}, key given: {})",
                pushkey.is_some()
            ),
        }
    }
}

pub enum PushEvent {
    /// What the server said, for a [`PushCmd::Discover`].
    Offer { request: u64, offer: Offer },
    /// The outcome of a [`PushCmd::Register`]; the error is for the user.
    Registered {
        request: u64,
        result: Result<(), String>,
    },
    /// The outcome of a [`PushCmd::Unregister`]; the error is for the user.
    Unregistered {
        request: u64,
        result: Result<(), String>,
    },
}

/// Never prints the gateway, nor the reason of a failure.
impl std::fmt::Debug for PushEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offer { request, offer } => {
                let said = match offer {
                    Offer::Offered(_) => "offered",
                    Offer::NotOffered => "not offered",
                    Offer::Unusable => "unusable",
                    Offer::Unreachable => "unreachable",
                };
                write!(f, "Offer(request {request}, {said})")
            }
            Self::Registered { request, result } => {
                write!(f, "Registered(request {request}, ok: {})", result.is_ok())
            }
            Self::Unregistered { request, result } => {
                write!(f, "Unregistered(request {request}, ok: {})", result.is_ok())
            }
        }
    }
}

// ----- the worker side ----------------------------------------------------------------

/// Lives as long as a session.
pub struct Push {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    /// The key of the pusher set in this session: what a logout removes.
    registered: Arc<Mutex<Option<String>>>,
    tasks: JoinSet<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Push {
    pub fn new(client: Client, events: crate::matrix::MatrixEventTx) -> Self {
        Self {
            client,
            events,
            registered: Arc::new(Mutex::new(None)),
            tasks: JoinSet::new(),
        }
    }

    /// Every request runs in a task of its own: none may hold up the session.
    pub fn handle(&mut self, command: PushCmd) {
        while self.tasks.try_join_next().is_some() {}
        tracing::debug!(?command, "push");
        let client = self.client.clone();
        let registered = Arc::clone(&self.registered);
        match command {
            PushCmd::Discover { request } => self.answer(
                "push::discover",
                move |offer| PushEvent::Offer { request, offer },
                Offer::Unreachable,
                async move { ask(&client).await },
            ),
            PushCmd::Register {
                request,
                gateway,
                subscription,
                lang,
            } => {
                let pushkey = subscription.pushkey().to_owned();
                let pusher = pusher(&gateway, &subscription, &lang);
                self.answer(
                    "push::register",
                    move |result| PushEvent::Registered { request, result },
                    Err("Something went wrong on this device; try again later".to_owned()),
                    async move {
                        match rt::timeout(SET_TIME, client.pusher().set(pusher, false)).await {
                            Ok(Ok(())) => {
                                *lock(&registered) = Some(pushkey);
                                Ok(())
                            }
                            Ok(Err(err)) => {
                                let why = crate::logsafe::kind(&err);
                                tracing::warn!(%why, "the pusher could not be set");
                                Err(format!(
                                    "Your server did not take this device for notifications ({why})"
                                ))
                            }
                            Err(_) => {
                                tracing::warn!("setting the pusher timed out");
                                Err("Your server did not answer; try again later".to_owned())
                            }
                        }
                    },
                );
            }
            PushCmd::Unregister { request, pushkey } => {
                let pushkey = pushkey.or_else(|| lock(&registered).clone());
                self.answer(
                    "push::unregister",
                    move |result| PushEvent::Unregistered { request, result },
                    Err(
                        "Something went wrong on this device; its notifications stop once the \
                         gateway finds this browser gone"
                            .to_owned(),
                    ),
                    async move {
                        match pushkey {
                            None => Ok(()),
                            Some(pushkey) => remove(&client, &registered, &pushkey, SET_TIME).await,
                        }
                    },
                );
            }
        }
    }

    /// Does `work` in a task of its own, and tells what came of it: a switch in the settings
    /// waits for it.
    fn answer<R: SendOutsideWasm + 'static>(
        &mut self,
        label: &'static str,
        event: impl FnOnce(R) -> PushEvent + SendOutsideWasm + 'static,
        panicked: R,
        work: impl Future<Output = R> + SendOutsideWasm + 'static,
    ) {
        let event = |result| MatrixEvent::Push(event(result));
        let events = self.events.clone();
        self.tasks
            .spawn(answer(label, events, event, panicked, work));
    }

    /// Before a logout: removes the pusher set in this session, waiting
    /// [`LOGOUT_TIME`] at most. The specification has the server drop a device's
    /// pushers with it, but not every server may.
    pub async fn before_logout(&mut self) {
        self.tasks.abort_all();
        let pushkey = lock(&self.registered).clone();
        if let Some(pushkey) = pushkey {
            let _ = remove(&self.client, &self.registered, &pushkey, LOGOUT_TIME).await;
        }
    }

    pub fn stop(&mut self) {
        self.tasks.abort_all();
    }
}

impl Drop for Push {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Removes the pusher with `pushkey`; forgets it as this session's once it is gone.
async fn remove(
    client: &Client,
    registered: &Mutex<Option<String>>,
    pushkey: &str,
    wait: Duration,
) -> Result<(), String> {
    match rt::timeout(wait, client.pusher().delete(pusher_ids(pushkey))).await {
        Ok(Ok(())) => {
            let mut kept = lock(registered);
            if kept.as_deref() == Some(pushkey) {
                *kept = None;
            }
            Ok(())
        }
        Ok(Err(err)) => {
            let why = crate::logsafe::kind(&err);
            tracing::warn!(%why, "the pusher could not be removed");
            Err(format!(
                "Your server could not be told ({why}); its notifications stop once the gateway finds this browser gone"
            ))
        }
        Err(_) => {
            tracing::warn!("removing the pusher timed out");
            Err("Your server did not answer; its notifications stop once the gateway finds this browser gone".to_owned())
        }
    }
}

/// What the server of the account's user id says in its `/.well-known/matrix/client`
/// (the file a client finds the homeserver by). Only that server is asked: people on
/// other servers get no push from a gateway that is not their server's.
async fn ask(client: &Client) -> Offer {
    let Some(url) = client
        .user_id()
        .and_then(|user| well_known_url(user.server_name().host()))
    else {
        return Offer::Unreachable;
    };
    // `Accept` is a simple header: the browser asks no CORS preflight for it.
    let request = client
        .http_client()
        .raw()
        .get(url)
        .header(header::ACCEPT, "application/json")
        .timeout(ASK_TIME);
    let response = match request.send().await {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "the server's well-known file could not be fetched");
            return Offer::Unreachable;
        }
    };
    let status = response.status();
    if status == StatusCode::NOT_FOUND {
        return Offer::NotOffered;
    }
    if !status.is_success() {
        tracing::debug!(%status, "the server's well-known file was refused");
        return Offer::Unreachable;
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_WELL_KNOWN as u64)
    {
        return Offer::Unusable;
    }
    match read_bounded(response).await {
        Some(body) => Offer::read(&body),
        None => Offer::Unreachable,
    }
}

/// `https://<host>/.well-known/matrix/client`, as the specification finds the file: by the
/// host of the user id's server name.
fn well_known_url(host: &str) -> Option<Url> {
    let url = Url::parse(&format!("https://{host}/.well-known/matrix/client")).ok()?;
    let fine = url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.path() == "/.well-known/matrix/client";
    fine.then_some(url)
}

/// The body, read piece by piece and given up a byte past [`MAX_WELL_KNOWN`] (which
/// [`Offer::read`] then refuses).
#[cfg(not(target_family = "wasm"))]
async fn read_bounded(mut response: matrix_sdk::reqwest::Response) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_WELL_KNOWN {
            break;
        }
    }
    Some(body)
}

/// The body. The browser's `fetch` gives it whole; a length that was announced has been
/// checked, and the wait is bounded by [`ASK_TIME`].
#[cfg(target_family = "wasm")]
async fn read_bounded(response: matrix_sdk::reqwest::Response) -> Option<Vec<u8>> {
    response.bytes().await.ok().map(|bytes| bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_request_that_panics_is_answered_as_that_request() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (events, mut told) = crate::matrix::matrix_event_channel();
        let mut push = Push::new(client, events);
        push.answer(
            "test",
            |offer| PushEvent::Offer { request: 4, offer },
            Offer::Unreachable,
            async { panic!("a secret address") },
        );
        let told = tokio::time::timeout(Duration::from_secs(20), told.recv()).await;
        assert!(matches!(
            told.expect("not answered"),
            Some(MatrixEvent::Push(PushEvent::Offer {
                request: 4,
                offer: Offer::Unreachable,
            }))
        ));
    }

    #[test]
    fn the_well_known_file_is_asked_of_the_host_of_the_server_name() {
        assert_eq!(
            well_known_url("example.org").unwrap().as_str(),
            "https://example.org/.well-known/matrix/client"
        );
        assert_eq!(
            well_known_url("[::1]").unwrap().as_str(),
            "https://[::1]/.well-known/matrix/client"
        );
        for wrong in ["", "exa mple.org", "example.org/path?", "a@b"] {
            let url = well_known_url(wrong);
            assert!(url.is_none(), "{wrong:?}: {url:?}");
        }
    }

    #[test]
    fn commands_and_events_print_no_keys_addresses_or_errors() {
        use base64::Engine as _;
        let key = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode({
            let mut key = [5u8; crate::push::KEY_LEN];
            key[0] = 4;
            key
        });
        let auth = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([6u8; 16]);
        let gateway = Gateway::for_test("https://gateway.example.org/_matrix/push/v1/notify", &key);
        let subscription =
            Subscription::for_test("https://fcm.googleapis.com/fcm/send/secret", &key, &auth);
        let shown = format!(
            "{:?} {:?} {:?} {:?} {:?}",
            PushCmd::Register {
                request: 1,
                gateway: gateway.clone(),
                subscription,
                lang: "de".into(),
            },
            PushCmd::Unregister {
                request: 2,
                pushkey: Some(key.clone()),
            },
            PushEvent::Offer {
                request: 3,
                offer: Offer::Offered(gateway),
            },
            PushEvent::Registered {
                request: 4,
                result: Err("refused by example.org".into()),
            },
            PushEvent::Unregistered {
                request: 5,
                result: Err("refused by example.org".into()),
            },
        );
        for private in ["example", "fcm", "secret", &key[..10], &auth[..10]] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
        assert!(shown.contains("Offer(request 3, offered)"), "{shown}");
    }
}
