//! From the address that the user typed to a client that can talk to the server there: finding
//! the server, the settings of every request, and refusing plain http where the user did not ask
//! for it. The client has no stores yet; `stores.rs` opens those.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use matrix_sdk::{Client, reqwest};
use url::Url;

use super::stores::encryption_settings;
use crate::logsafe::Why;
use crate::matrix::reason::explain;

/// Whether what is sent to `homeserver`, as the user typed it or a session was saved with
/// it, goes over https alone: always, but where that address itself says `http://`.
pub(super) fn https_only(homeserver: &str) -> bool {
    !Url::parse(homeserver).is_ok_and(|url| url.scheme() == "http")
}

/// What sends the requests of a client; with `https_only` it sends none over plain http,
/// wherever the server or one of its answers leads. Otherwise the settings are those the
/// SDK gives its own (matrix-sdk 0.21, `HttpSettings::make_client`; the time for one
/// request is that of [`crate::matrix::requests`]' policies, which leave it at the SDK's).
pub(in crate::matrix) fn http_client(https_only: bool) -> reqwest::ClientBuilder {
    let client = reqwest::Client::builder()
        .user_agent("matrix-rust-sdk")
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .http2_keep_alive_interval(Duration::from_secs(10))
        .http2_keep_alive_timeout(Duration::from_secs(5))
        .http2_keep_alive_while_idle(true)
        .timeout(Duration::from_secs(30))
        .https_only(https_only);
    // The https address of the tests' server has no certificate to check.
    #[cfg(test)]
    let client = client.tls_danger_accept_invalid_certs(true);
    client
}

/// The server a login is made at.
#[derive(Clone, Copy)]
pub(super) enum LoginAt<'a> {
    /// As the user typed it.
    Typed(&'a str),
    /// Of the session that is logged in again. Saved with `http://`, it counts as typed
    /// so: nobody can type anything there.
    Again(&'a str),
}

impl LoginAt<'_> {
    fn address(&self) -> &str {
        match self {
            Self::Typed(address) | Self::Again(address) => address,
        }
    }

    /// Why no login came of it: `otherwise`, unless `err` is that the server led to plain
    /// http.
    pub(super) fn failed(
        &self,
        err: &(dyn std::error::Error + 'static),
        otherwise: String,
    ) -> anyhow::Error {
        if crate::logsafe::kind(err) == crate::logsafe::PLAIN_HTTP {
            self.plain_http(None).into()
        } else {
            anyhow!(otherwise)
        }
    }

    /// Why the server did not take a login, or was not asked in the end: with `err`, that is
    /// told apart, as only the first says anything about the name and the password.
    pub(super) fn not_taken(&self, err: &(dyn std::error::Error + 'static)) -> anyhow::Error {
        let why = explain(err);
        self.failed(
            err,
            match crate::logsafe::kind(err) {
                Why::Http { .. } => format!("login was refused: {why}"),
                Why::Network(_) | Why::Io(_) | Why::Word(_) => format!("could not log in: {why}"),
            },
        )
    }

    fn plain_http(&self, at: Option<&Url>) -> PlainHttp {
        match self {
            Self::Typed(_) => PlainHttp::Typed {
                at: at
                    .filter(|url| {
                        // One to type, that shows whose server it is.
                        url.scheme() == "http"
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
                    .map(|url| url.as_str().trim_end_matches('/').to_owned())
                    .filter(|at| at.len() <= PlainHttp::SHOWN_MOST),
            },
            Self::Again(_) => PlainHttp::Again,
        }
    }
}

/// There is no login, as the server leads to an address on plain http that nobody typed.
/// Its text is for the login screen; the log has [`crate::logsafe::PLAIN_HTTP`] for it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum PlainHttp {
    /// `at`: that address, where the server's settings name one that can be typed.
    Typed {
        at: Option<String>,
    },
    Again,
}

impl PlainHttp {
    /// A longer address is not shown.
    const SHOWN_MOST: usize = 100;
}

/// Hand-written: the address stays out of logs.
impl std::fmt::Debug for PlainHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PlainHttp")
    }
}

impl std::fmt::Display for PlainHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let at = match self {
            Self::Typed { at: Some(at) } => at,
            Self::Typed { at: None } | Self::Again => "http://",
        };
        write!(
            f,
            "This server points to an unencrypted address ({at}), so nothing was sent to it. "
        )?;
        f.write_str(match self {
            Self::Typed { at: Some(_) } => {
                "To log in there all the same, type that address as the homeserver."
            }
            Self::Typed { at: None } => {
                "To log in there all the same, type your server's address with http:// in front."
            }
            Self::Again => "Your session and its keys are kept: try again later.",
        })
    }
}

impl std::error::Error for PlainHttp {}

/// For authentication before committing to a local store: probes homeserver / runs login in
/// memory so failed attempts or mismatched re-auths never touch `<data>/store`.
///
/// Unless the address is on plain http itself ([`https_only`]), the client is at one on
/// https and sends nothing over plain http. Where the server's settings name such an
/// address, the login is made at the one it was given, if that is a homeserver itself;
/// [`PlainHttp`] if not. It stays there: an address that comes with the answer to a login
/// is not taken.
pub(super) async fn discover_memory_client(at: LoginAt<'_>) -> Result<Client> {
    discover_within(at, crate::matrix::requests::STEP).await
}

/// `at_itself`: how long the address itself is asked whether it is a homeserver, after its
/// settings have named another.
pub(super) async fn discover_within(at: LoginAt<'_>, at_itself: Duration) -> Result<Client> {
    let homeserver = at.address();
    if let Some(msg) = crate::matrix::auth::homeserver_syntax_error(homeserver) {
        bail!("{msg}");
    }
    let https_only = https_only(homeserver);
    let http = https_only
        .then(|| http_client(true).build())
        .transpose()
        .context("could not set up https")?;
    let on_https = |client: &Client| client.homeserver().scheme() == "https";
    let named = match memory_client(homeserver, http.clone(), true).await {
        Ok(client) if !https_only || on_https(&client) => return Ok(client),
        Ok(client) => client.homeserver(),
        // Its settings could not be had; the SDK has asked the address itself then.
        Err(err) if crate::logsafe::kind(&err) == crate::logsafe::PLAIN_HTTP => {
            return Err(at.plain_http(None).into());
        }
        Err(err) => {
            return Err(err).with_context(|| format!("could not log in at {homeserver:?}"));
        }
    };
    match crate::rt::timeout(at_itself, memory_client(homeserver, http, false)).await {
        Ok(Ok(client)) if on_https(&client) => Ok(client),
        _ => Err(at.plain_http(Some(&named)).into()),
    }
}

/// A client in memory for the server at `homeserver`: the one its settings name with
/// `settings`, else that very address. `http` sends its requests, if it is not the SDK's
/// own that does.
async fn memory_client(
    homeserver: &str,
    http: Option<reqwest::Client>,
    settings: bool,
) -> std::result::Result<Client, matrix_sdk::ClientBuildError> {
    let mut builder = Client::builder()
        .server_name_or_homeserver_url(homeserver)
        .disable_well_known_lookup(!settings)
        .respect_login_well_known(false)
        .request_config(crate::matrix::requests::config())
        .with_encryption_settings(encryption_settings())
        .with_threading_support(crate::matrix::threads::SUPPORT)
        .handle_refresh_tokens();
    if let Some(http) = http {
        builder = builder.http_client(http);
    }
    builder.build().await
}
