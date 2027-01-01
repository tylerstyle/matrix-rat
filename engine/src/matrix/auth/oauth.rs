//! Logging in by the browser with OAuth 2.0, by redirect (docs/developers/WEB-PHASE-2.md §2): the
//! page goes to the account service, which sends the browser back to the page's own
//! address with `?code=…&state=…` (or `?error=…`).
//!
//! matrix-sdk keeps the PKCE verifier and the state of a started login only in memory,
//! and the redirect loads the page anew; so the SDK discovers the server and registers
//! the client, and this module keeps the login under way in `sessionStorage` (this tab
//! only) with a copy in `localStorage` by its state ([`UNDER_WAY`]), reads the answer,
//! and makes the token request's body; `browser` sends it and
//! hands the tokens to `Client::restore_session`, as the SDK's own login would. What is
//! here is pure, tested natively.
//!
//! The verifier, the state, the code and the tokens are secrets: nothing here has a
//! `Debug`, and none of them goes into a log, a note or an error. Clearing them from
//! memory is best effort: the login under way clears its verifier and state when it
//! goes, the code, the parameters of an answer and the request bodies are `Zeroizing`
//! or cleared when they go; the copies serde, reqwest and the browser's storage make
//! are not ours to clear. A login taken or given up leaves its state in `localStorage`
//! as a mark for half an hour ([`UNDER_WAY`]), where it no longer opens anything.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use matrix_sdk::HttpError;
use matrix_sdk::authentication::oauth::OAuthError;
use matrix_sdk::authentication::oauth::error::OAuthClientRegistrationError;
use matrix_sdk::ruma::OwnedUserId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::{Zeroize, Zeroizing};

pub(crate) use super::https_or_loopback;
use super::is_loopback;
use super::kv::{Kv, Refused};
use crate::logsafe::{self, Why};
use crate::matrix::reason::explain;

/// The login under way, in `sessionStorage`.
pub(crate) const PENDING: &str = "mr.oauth.pending";
/// Copies of the logins under way, in `localStorage` by their state. Chrome's
/// back/forward cache may give a page that comes back from the account service a stale
/// copy of the tab's `sessionStorage`: the one a page of the same process froze with
/// when it went into that cache, holding an earlier login under way or none (seen with
/// a login again after a Cancel or a logout, check/smoke.mjs part "oauth"). The answer
/// finds its login here by its own state. A login taken or given up stays as a mark
/// without its secrets, as long as a copy would: a stale `sessionStorage` that holds it
/// again is known for one, and no answer finishes it.
pub(crate) const UNDER_WAY: &str = "mr.oauth.under_way";
/// How long a copy waits for its answer and a mark stays (ms), and how many are kept at
/// most (marks go first).
const COPY_MAX_AGE_MS: f64 = 1_800_000.0;
const COPIES_MAX: usize = 8;
/// The registered client ids, in `localStorage`, by account service and redirect address.
pub(crate) const CLIENTS: &str = "mr.oauth.clients";
/// The stable scope names (the SDK's since 0.20): the whole client-server API, and the
/// device the token is for.
const SCOPE_API: &str = "urn:matrix:client:api:*";
const SCOPE_DEVICE: &str = "urn:matrix:client:device:";
/// Random bytes in a PKCE verifier (43 characters, RFC 7636 §4.1) and in a state.
pub(crate) const VERIFIER_RANDOM: usize = 32;
pub(crate) const STATE_RANDOM: usize = 16;
/// The error codes an account service may answer with (RFC 6749 §4.1.2.1 for the
/// authorization, §5.2 for the token request): shown as they are; any other as
/// [`OTHER_CODE`].
const ERROR_CODES: [&str; 10] = [
    "invalid_request",
    "unauthorized_client",
    "access_denied",
    "unsupported_response_type",
    "invalid_scope",
    "server_error",
    "temporarily_unavailable",
    "invalid_client",
    "invalid_grant",
    "unsupported_grant_type",
];
const OTHER_CODE: &str = "other";

/// Said by the login screen.
pub(crate) const ORPHAN: &str = "No OAuth login was started here; try again here.";
pub(crate) const OTHER_LOGIN: &str =
    "The answer that came back is not for the login started here; try again here.";
/// The answer came after its login had waited longer than it is kept ([`COPY_MAX_AGE_MS`]).
pub(crate) const TOO_LATE: &str = "The login by the browser took too long; try again here.";
/// The answer names another account service than the one the login went to (RFC 9207's
/// `iss`), or none where the account service said it names itself.
pub(crate) const OTHER_SERVICE: &str = "The answer that came back is not from the account \
     service this login went to; try again here.";
/// Nobody was there to ask for the tokens, or the login under way names no address for it.
pub(crate) const NOT_REACHED: &str = "The account service could not be reached; try again here.";
pub(crate) const NOT_READ: &str = "The account service's answer could not be read; try again here.";
pub(crate) const INVALID_CLIENT: &str = "The account service no longer knows this app's \
     registration: log in with the browser again to register it anew.";
/// Said while the login starts again by itself after `invalid_client`.
pub(crate) const REGISTERING_AGAIN: &str =
    "The account service no longer knew this app: registering it again.";

/// How this page registers with an account service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Registration {
    /// On https: a web client, the app's address its `client_uri`.
    Web,
    /// On http://localhost, 127.0.0.1 or [::1] (`trunk serve`): a native client with a
    /// loopback redirect, since account services refuse a web client with one.
    Native,
}

/// How a page at `protocol` (`location.protocol`, with its colon) and `hostname`
/// (`location.hostname`) registers; None on plain http elsewhere (a phone on the LAN),
/// where a login by the browser is not offered.
pub(crate) fn registration_kind(protocol: &str, hostname: &str) -> Option<Registration> {
    match protocol {
        "https:" => Some(Registration::Web),
        "http:" if is_loopback(hostname) => Some(Registration::Native),
        _ => None,
    }
}

/// The account service's endpoints must be https: the code and the tokens go there.
pub(crate) fn require_https(url: &Url) -> bool {
    url.scheme() == "https"
}

/// A PKCE verifier from random bytes (base64url, RFC 7636 §4.1).
pub(crate) fn verifier(random: &[u8; VERIFIER_RANDOM]) -> String {
    URL_SAFE_NO_PAD.encode(random)
}

/// The S256 challenge of `verifier` (RFC 7636 §4.2).
pub(crate) fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A state from random bytes.
pub(crate) fn state(random: &[u8; STATE_RANDOM]) -> String {
    URL_SAFE_NO_PAD.encode(random)
}

/// The scope of a login: the API, for `device_id`.
fn scope(device_id: &str) -> String {
    format!("{SCOPE_API} {SCOPE_DEVICE}{device_id}")
}

/// A login under way, kept over the redirect in this tab's `sessionStorage` (and a copy
/// in [`UNDER_WAY`]).
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Pending {
    pub homeserver: String,
    pub issuer: String,
    pub client_id: String,
    pub token_endpoint: String,
    /// Where tokens that are not kept are revoked (RFC 7009): those of a login that
    /// could not be finished here. Empty in a login under way written before it.
    #[serde(default)]
    pub revocation_endpoint: String,
    pub redirect_uri: String,
    pub state: String,
    pub verifier: String,
    /// The device the login asks for (in its scope). `whoami` names the one the token
    /// is for, which the session's stores are made for.
    pub device_id: String,
    /// The account service said it names itself in its answer (RFC 9207,
    /// `authorization_response_iss_parameter_supported`): an answer without `iss` is
    /// not used.
    #[serde(default)]
    pub iss_required: bool,
    /// The homeserver as it was typed on the login screen, for the screen to show
    /// again if the login does not finish (never in an address).
    #[serde(default)]
    pub typed_homeserver: Option<String>,
    /// A login again of the saved session's device and stores (`reauth_browser`).
    #[serde(default)]
    pub reauth: bool,
    /// The account the login again was for, kept in the browser's storage only (this
    /// tab's, and the copy in [`UNDER_WAY`] until the login is taken; never in an
    /// address). None on a fresh login, or a login under way written before it.
    #[serde(default)]
    pub reauth_user: Option<String>,
    /// The login started again by itself after the token endpoint's `invalid_client`:
    /// it does not start again a second time.
    #[serde(default)]
    pub again: bool,
    /// A copy was kept in [`UNDER_WAY`] ([`keep_copy`]): only the copy can then be
    /// answered, an answer finds no login here without it. False in a login under way
    /// written before it, or when the browser refused the copy.
    #[serde(default)]
    pub copied: bool,
}

impl Pending {
    pub(crate) fn write(&self, kv: &dyn Kv) -> Result<(), Refused> {
        let text = Zeroizing::new(serde_json::to_string(self).map_err(|_| Refused)?);
        kv.set(PENDING, &text)
    }

    /// The account and device a login again was for: the account saved with the login
    /// (`reauth_user`, falling back to `confirmed_user` for a login under way written
    /// before it), paired with the device the login asked for.
    pub(crate) fn relogin_target<'a>(&'a self, confirmed_user: &'a str) -> (&'a str, &'a str) {
        (
            self.reauth_user.as_deref().unwrap_or(confirmed_user),
            self.device_id.as_str(),
        )
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.verifier.zeroize();
        self.state.zeroize();
    }
}

/// An entry of [`UNDER_WAY`]: when it was kept or marked (ms since 1970), and the login
/// under way; None once it was taken or given up (a mark: the login's secrets are gone).
#[derive(Serialize, Deserialize)]
struct Kept {
    at: f64,
    #[serde(default)]
    pending: Option<Pending>,
}

impl Kept {
    fn fresh(&self, now: f64) -> bool {
        (now - self.at).abs() < COPY_MAX_AGE_MS
    }
}

/// The entries of [`UNDER_WAY`] by state; the states are cleared from memory when they go.
#[derive(Default)]
struct Copies(BTreeMap<String, Kept>);

impl Drop for Copies {
    fn drop(&mut self) {
        for (mut state, _) in std::mem::take(&mut self.0) {
            state.zeroize();
        }
    }
}

impl Copies {
    /// The entries in `local`. An entry this version cannot read (damaged, or written by
    /// another) is left out, and goes at the next write; the others stay.
    fn read(local: &dyn Kv) -> Self {
        let text = local.get(UNDER_WAY).map(Zeroizing::new);
        let entries: BTreeMap<String, serde_json::Value> = text
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default();
        let mut copies = Self::default();
        for (mut state, entry) in entries {
            match serde_json::from_value::<Kept>(entry) {
                Ok(kept) => {
                    copies.0.insert(state, kept);
                }
                Err(_) => state.zeroize(),
            }
        }
        copies
    }

    fn write(&self, local: &dyn Kv) -> Result<(), Refused> {
        if self.0.is_empty() {
            local.remove(UNDER_WAY);
            return Ok(());
        }
        let text = Zeroizing::new(serde_json::to_string(&self.0).map_err(|_| Refused)?);
        local.set(UNDER_WAY, &text)
    }

    /// Takes the entry of `state` out.
    fn take(&mut self, state: &str) -> Option<Kept> {
        let (mut key, kept) = self.0.remove_entry(state)?;
        key.zeroize();
        Some(kept)
    }

    /// The login `state` was taken or given up at `now`: its copy goes, a mark stays.
    fn mark(&mut self, state: &str, now: f64) {
        self.take(state);
        self.0.insert(
            state.to_owned(),
            Kept {
                at: now,
                pending: None,
            },
        );
    }

    /// Drops the entries older than [`COPY_MAX_AGE_MS`] (or as far ahead of `now`, a
    /// clock set back), then beyond [`COPIES_MAX`] the marks and then the copies, the
    /// oldest first.
    fn prune(&mut self, now: f64) {
        let old: Vec<Zeroizing<String>> = self
            .0
            .iter()
            .filter(|(_, kept)| !kept.fresh(now))
            .map(|(state, _)| Zeroizing::new(state.clone()))
            .collect();
        for state in &old {
            self.take(state);
        }
        while self.0.len() > COPIES_MAX {
            let first = self
                .0
                .iter()
                .min_by(|a, b| {
                    let (a, b) = (a.1, b.1);
                    a.pending
                        .is_some()
                        .cmp(&b.pending.is_some())
                        .then(a.at.total_cmp(&b.at))
                })
                .map(|(state, _)| Zeroizing::new(state.clone()));
            match first {
                Some(state) => self.take(&state),
                None => break,
            };
        }
    }
}

/// The state of this tab's login under way, if one can be read.
fn tab_state(session: &dyn Kv) -> Option<Zeroizing<String>> {
    session
        .get(PENDING)
        .map(Zeroizing::new)
        .and_then(|text| serde_json::from_str::<Pending>(&text).ok())
        .map(|pending| Zeroizing::new(pending.state.clone()))
}

/// Keeps a copy of `pending` in `local` by its state, at `now` (ms since 1970), for its
/// answer to find whatever the tab's `sessionStorage` holds then; old entries go.
/// Whether it was kept (best effort: without it the answer reads this tab's).
pub(crate) fn keep_copy(local: &dyn Kv, pending: &Pending, now: f64) -> bool {
    let mut copies = Copies::read(local);
    copies.take(&pending.state);
    copies.0.insert(
        pending.state.clone(),
        Kept {
            at: now,
            pending: Some(pending.clone()),
        },
    );
    copies.prune(now);
    copies
        .0
        .get(&pending.state)
        .is_some_and(|kept| kept.pending.is_some())
        && copies.write(local).is_ok()
}

/// The login under way whose state is `state` was given up in this page at `now` (Esc,
/// or it could not be kept): its copy goes, a mark stays, and it goes from this tab if
/// it is still the one under way there (another page of this tab may have started one
/// since). Its client id stays: the account service never said it does not know it.
/// Whether anything went.
pub(crate) fn give_up(session: &dyn Kv, local: &dyn Kv, state: &str, now: f64) -> bool {
    let ours = tab_state(session).is_some_and(|tab| tab.as_str() == state);
    if ours {
        session.remove(PENDING);
    }
    let mut copies = Copies::read(local);
    copies.prune(now);
    let copied = copies
        .0
        .get(state)
        .is_some_and(|kept| kept.pending.is_some());
    if ours || copied {
        copies.mark(state, now);
        let _ = copies.write(local);
    }
    ours || copied
}

/// A logout, or a session the server no longer accepts, at `now`: this tab's login under
/// way goes, and every copy in [`UNDER_WAY`] becomes a mark, so that no verifier stays
/// and no answer finishes one (one page runs on an origin, web/src/lock.rs: another
/// tab's would be one left behind).
pub(crate) fn forget_under_way(session: &dyn Kv, local: &dyn Kv, now: f64) {
    let tab = tab_state(session);
    session.remove(PENDING);
    let mut copies = Copies::read(local);
    copies.prune(now);
    let under_way: Vec<Zeroizing<String>> = copies
        .0
        .iter()
        .filter(|(_, kept)| kept.pending.is_some())
        .map(|(state, _)| Zeroizing::new(state.clone()))
        .chain(tab)
        .collect();
    for state in &under_way {
        copies.mark(state, now);
    }
    copies.prune(now);
    let _ = copies.write(local);
}

/// Where the browser is sent: the authorization endpoint with the login's parameters,
/// and for a login again the account (`login_hint`, as the SDK's `user_id_hint`).
pub(crate) fn authorization_url(endpoint: &Url, pending: &Pending, user: Option<&str>) -> Url {
    let mut url = endpoint.clone();
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("response_mode", "query")
            .append_pair("client_id", &pending.client_id)
            .append_pair("redirect_uri", &pending.redirect_uri)
            .append_pair("scope", &scope(&pending.device_id))
            .append_pair("state", &pending.state)
            .append_pair("code_challenge", &challenge(&pending.verifier))
            .append_pair("code_challenge_method", "S256");
        if let Some(user) = user {
            query.append_pair("login_hint", &format!("mxid:{user}"));
        }
    }
    url
}

/// The parameters of an address; cleared from memory when they go (the code and the
/// state are among them).
struct Parameters(Vec<(String, String)>);

impl std::ops::Deref for Parameters {
    type Target = [(String, String)];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for Parameters {
    fn drop(&mut self) {
        for (name, value) in &mut self.0 {
            name.zeroize();
            value.zeroize();
        }
    }
}

/// The parameters of `search` (`location.search`, with or without its `?`).
fn parameters(search: &str) -> Parameters {
    let query = search.strip_prefix('?').unwrap_or(search);
    Parameters(
        url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect(),
    )
}

fn values<'a>(parameters: &'a [(String, String)], name: &'a str) -> impl Iterator<Item = &'a str> {
    parameters
        .iter()
        .filter(move |(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// Whether the page's address holds an account service's answer: a state, and a code
/// or an error.
pub(crate) fn is_answer(search: &str) -> bool {
    let parameters = parameters(search);
    let has = |name| values(&parameters, name).next().is_some();
    has("state") && (has("code") || has("error"))
}

/// The answer to the login under way.
pub(crate) enum Answer {
    /// The code, for the token request.
    Code(Zeroizing<String>),
    /// The account service said no (`access_denied`: refused or cancelled), with its
    /// error code ([`error_code`]).
    Refused(&'static str),
}

/// An answer that cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unusable {
    /// Its state is not the login's: an answer to another login, or one made up.
    OtherLogin,
    /// Its `iss` is not the account service the login went to, or it has none where
    /// that account service names itself (RFC 9207): a mix-up of account services.
    OtherService,
    /// Neither a code nor an error.
    NoCode,
}

/// Reads the answer in `search` to the login `pending`. The state is checked first, then
/// the account service it names (RFC 9207), for an error too.
pub(crate) fn read_answer(search: &str, pending: &Pending) -> Result<Answer, Unusable> {
    let parameters = parameters(search);
    let states: Vec<&str> = values(&parameters, "state").collect();
    if states != [pending.state.as_str()] {
        return Err(Unusable::OtherLogin);
    }
    let issuers: Vec<&str> = values(&parameters, "iss").collect();
    match issuers.as_slice() {
        [] if !pending.iss_required => {}
        [iss] if same_issuer(iss, &pending.issuer) => {}
        _ => return Err(Unusable::OtherService),
    }
    if let Some(error) = values(&parameters, "error").next() {
        return Ok(Answer::Refused(error_code(error)));
    }
    let codes: Vec<&str> = values(&parameters, "code").collect();
    match codes.as_slice() {
        [code] if !code.is_empty() => Ok(Answer::Code(Zeroizing::new((*code).to_owned()))),
        _ => Err(Unusable::NoCode),
    }
}

/// Whether the answer's `iss` is the account service's issuer. RFC 9207 compares the
/// two as strings; the issuer kept was read as a URL (which writes `https://a.example`
/// as `https://a.example/`), so the answer's is read the same way before they are
/// compared. Nothing that is not the same address compares equal.
fn same_issuer(iss: &str, issuer: &str) -> bool {
    match (Url::parse(iss), Url::parse(issuer)) {
        (Ok(iss), Ok(issuer)) => iss == issuer,
        _ => false,
    }
}

/// An OAuth error code as it may be shown: one of RFC 6749's, else [`OTHER_CODE`] (what
/// an account service writes there is not shown).
fn error_code(raw: &str) -> &'static str {
    ERROR_CODES
        .into_iter()
        .find(|code| *code == raw)
        .unwrap_or(OTHER_CODE)
}

/// Said where the homeserver has no account service.
pub(crate) const NOT_OFFERED: &str =
    "This homeserver offers no login by the browser; log in with a password.";

/// What the login screen says when a request for a login failed with `err`: `no`, if the server said
/// no. One that has a problem or too much to do, or whose answer nobody got or could read, has refused
/// nothing: then why it came to nothing, as the same may be tried again.
fn came_to_nothing(err: &(dyn std::error::Error + 'static), no: impl FnOnce() -> String) -> String {
    if logsafe::kind(err).is_refusal() {
        no()
    } else {
        format!("Could not log in: {}.", explain(err))
    }
}

/// What it says when nothing came of a login by password.
pub(crate) fn not_logged_in(err: &matrix_sdk::Error) -> String {
    let why = logsafe::kind(err);
    if why.nobody_was_reached() {
        return "Could not reach the homeserver.".to_owned();
    }
    came_to_nothing(err, || {
        if matches!(why, Why::Http { status: 403, .. }) {
            "The server refused this user name and password.".to_owned()
        } else {
            format!("The login was refused: {}.", explain(err))
        }
    })
}

/// What it says when the homeserver was asked for its account service and named none. Only the server
/// itself can say that it has none.
pub(crate) fn no_account_service(err: &HttpError) -> String {
    came_to_nothing(err, || NOT_OFFERED.to_owned())
}

/// What it says when the account service did not register this page.
pub(crate) fn not_registered(err: &OAuthError) -> String {
    const REFUSED: &str = "The account service refused to register this page.";
    // (One that names no address for it registers nobody.)
    if let OAuthError::ClientRegistration(OAuthClientRegistrationError::NotSupported) = err {
        return REFUSED.to_owned();
    }
    came_to_nothing(err, || REFUSED.to_owned())
}

/// What it says when the homeserver was asked whose a new login by the browser is, and did not say.
pub(crate) fn not_confirmed(err: &matrix_sdk::reqwest::Error) -> String {
    came_to_nothing(err, || {
        "The homeserver refused the new login; try again here.".to_owned()
    })
}

/// What it says when the account service was asked for the tokens of a login, and no answer of it came
/// whole.
pub(crate) fn not_answered(err: &matrix_sdk::reqwest::Error) -> String {
    let why = logsafe::kind(err);
    if why.nobody_was_reached() {
        NOT_REACHED.to_owned()
    } else if why == logsafe::BROKEN_ANSWER {
        NOT_READ.to_owned()
    } else {
        format!("Could not log in: {}.", explain(err))
    }
}

/// What it says when nothing came of a login, and only the kind of the failure is known.
pub(crate) fn because(why: Why) -> String {
    format!("Could not log in: {}.", why.in_words())
}

/// What the login screen says of a refusal with this error `code` ([`error_code`]).
pub(crate) fn refused_note(code: &str) -> String {
    if code == OTHER_CODE {
        return because(logsafe::account_service_said(code));
    }
    format!("The login was not completed ({code}); try again here.")
}

/// The token request's body (`application/x-www-form-urlencoded`).
pub(crate) fn token_request(pending: &Pending, code: &str) -> Zeroizing<String> {
    Zeroizing::new(
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", code)
            .append_pair("redirect_uri", &pending.redirect_uri)
            .append_pair("client_id", &pending.client_id)
            .append_pair("code_verifier", &pending.verifier)
            .finish(),
    )
}

/// The body of a revocation (RFC 7009) of `token` (`hint`: `access_token` or
/// `refresh_token`), for the client `client_id`.
pub(crate) fn revocation_request(token: &str, hint: &str, client_id: &str) -> Zeroizing<String> {
    Zeroizing::new(
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("token", token)
            .append_pair("token_type_hint", hint)
            .append_pair("client_id", client_id)
            .finish(),
    )
}

/// The token that ends a login that is not kept, with its `token_type_hint`: the refresh
/// token, which lasts as long as the login does, else the access token. Never both: once
/// the first has ended the login, a server may refuse the second, and it would look as if
/// the login were still there.
pub(crate) fn ends_login<'a>(access: &'a str, refresh: Option<&'a str>) -> (&'a str, &'static str) {
    match refresh {
        Some(refresh) => (refresh, "refresh_token"),
        None => (access, "access_token"),
    }
}

/// The tokens the token endpoint granted.
pub(crate) struct Granted {
    pub access_token: String,
    pub refresh_token: Option<String>,
}

/// Reads a successful token answer: a bearer access token, and a refresh token if
/// there is one.
pub(crate) fn read_granted(body: &str) -> Option<Granted> {
    #[derive(Deserialize)]
    struct Answer {
        access_token: String,
        #[serde(default)]
        refresh_token: Option<String>,
        #[serde(default)]
        token_type: Option<String>,
    }
    let answer: Answer = serde_json::from_str(body).ok()?;
    let bearer = answer
        .token_type
        .as_deref()
        .is_none_or(|kind| kind.eq_ignore_ascii_case("bearer"));
    (bearer && !answer.access_token.is_empty()).then_some(Granted {
        access_token: answer.access_token,
        refresh_token: answer.refresh_token.filter(|token| !token.is_empty()),
    })
}

/// Why the answer to `/account/whoami` cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotWhoAmI {
    /// Not an answer with an account in it.
    Unreadable,
    /// It names no device: the stores could not be made for one.
    NoDevice,
}

/// Who the access token is for: the account and the device, from `/account/whoami`'s
/// answer. The session's stores are made for this device, whichever the login asked
/// for (a server may give another: docs/developers/WEB-PHASE-2.md §2, a new device's fresh store).
pub(crate) fn read_whoami(body: &str) -> Result<(OwnedUserId, String), NotWhoAmI> {
    #[derive(Deserialize)]
    struct WhoAmI {
        user_id: String,
        #[serde(default)]
        device_id: Option<String>,
    }
    let answer: WhoAmI = serde_json::from_str(body).map_err(|_| NotWhoAmI::Unreadable)?;
    let user = OwnedUserId::try_from(answer.user_id).map_err(|_| NotWhoAmI::Unreadable)?;
    match answer.device_id {
        Some(device) if !device.trim().is_empty() => Ok((user, device)),
        Some(_) | None => Err(NotWhoAmI::NoDevice),
    }
}

/// Why the token endpoint gave no tokens, where it answered with an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoTokens {
    /// It no longer knows the client id: the entry goes from the cache, and the login
    /// starts again with a new registration, once ([`after_invalid_client`]).
    InvalidClient,
    /// It said no, with this error code of RFC 6749's.
    Refused(&'static str),
    /// Anything else: mostly it has a problem or too much to do, and has refused nothing.
    Because(Why),
}

impl NoTokens {
    /// Reads the token endpoint's error answer (RFC 6749 §5.2), which has this HTTP `status`. That
    /// counts where the answer names no error that is known: it may be of a proxy before the service.
    pub(crate) fn read(status: u16, body: &str) -> Self {
        #[derive(Deserialize)]
        struct Error {
            error: String,
        }
        let code = match serde_json::from_str::<Error>(body) {
            Ok(Error { error }) => error_code(&error),
            Err(_) => OTHER_CODE,
        };
        let why = match code {
            "invalid_client" => return Self::InvalidClient,
            OTHER_CODE => Why::Http { status, code: None },
            code => logsafe::account_service_said(code),
        };
        if why.is_refusal() && code != OTHER_CODE {
            Self::Refused(code)
        } else {
            Self::Because(why)
        }
    }

    /// For the browser's console.
    pub(crate) fn in_the_console(self) -> &'static str {
        match self {
            Self::Because(why) if !why.is_refusal() => "nothing came of the token request",
            Self::InvalidClient | Self::Refused(_) | Self::Because(_) => {
                "the token request was refused"
            }
        }
    }
}

/// What follows the token endpoint's `invalid_client` for the login `pending`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AfterInvalidClient {
    /// The login starts again at once, registering anew.
    StartAgain,
    /// It was started again already: the login screen says so, and the user decides.
    GiveUp,
}

pub(crate) fn after_invalid_client(pending: &Pending) -> AfterInvalidClient {
    if pending.again {
        AfterInvalidClient::GiveUp
    } else {
        AfterInvalidClient::StartAgain
    }
}

/// Where a client id was registered: the account service (as the homeserver names
/// it), the homeserver that named it, and the page's redirect address. A homeserver
/// that names another's account service (with a registration endpoint of its own) has
/// entries of its own; the released app, a local `trunk serve` and a preview at another
/// path never share a client id.
pub(crate) struct Registered<'a> {
    pub issuer: &'a str,
    pub homeserver: &'a str,
    pub redirect_uri: &'a str,
}

impl Registered<'_> {
    /// The cache's key. (A space cannot be in an address.)
    fn key(&self) -> String {
        format!("{} {} {}", self.issuer, self.homeserver, self.redirect_uri)
    }
}

impl Pending {
    /// Where this login's client id was registered.
    pub(crate) fn registered(&self) -> Registered<'_> {
        Registered {
            issuer: &self.issuer,
            homeserver: &self.homeserver,
            redirect_uri: &self.redirect_uri,
        }
    }
}

/// The cache; one that cannot be read is empty. Entries of an older key (account
/// service and redirect address only) are left out: they go at the next write.
fn clients(kv: &dyn Kv) -> BTreeMap<String, String> {
    let mut clients: BTreeMap<String, String> = kv
        .get(CLIENTS)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    clients.retain(|key, _| key.split(' ').count() == 3);
    clients
}

fn write_clients(kv: &dyn Kv, clients: &BTreeMap<String, String>) -> Result<(), Refused> {
    if clients.is_empty() {
        kv.remove(CLIENTS);
        return Ok(());
    }
    let text = serde_json::to_string(clients).map_err(|_| Refused)?;
    kv.set(CLIENTS, &text)
}

/// The client id registered at `at`, if there is one.
pub(crate) fn cached_client(kv: &dyn Kv, at: &Registered<'_>) -> Option<String> {
    clients(kv).remove(&at.key())
}

/// Keeps a newly registered client id.
pub(crate) fn remember_client(
    kv: &dyn Kv,
    at: &Registered<'_>,
    client_id: &str,
) -> Result<(), Refused> {
    let mut clients = clients(kv);
    clients.insert(at.key(), client_id.to_owned());
    write_clients(kv, &clients)
}

/// Drops `client_id` from the cache, if it is still the one kept for `at` (a newer
/// registration stays).
pub(crate) fn forget_client(kv: &dyn Kv, at: &Registered<'_>, client_id: &str) {
    let mut clients = clients(kv);
    let key = at.key();
    if clients.get(&key).map(String::as_str) == Some(client_id) {
        clients.remove(&key);
        let _ = write_clients(kv, &clients);
    }
}

/// What a page start finds of a login by the browser.
pub(crate) enum Return {
    /// No login was under way in this tab, and no answer came.
    Nothing,
    /// The answer to the login under way.
    Answered {
        pending: Pending,
        search: Zeroizing<String>,
    },
    /// An answer, but no login under way here for it: one started in another tab
    /// (Safari and the home-screen app have a storage each), or one taken or given up
    /// already.
    Orphan,
    /// The answer to this tab's login under way, which waited longer than a copy is
    /// kept ([`COPY_MAX_AGE_MS`]): not used.
    TooLate { pending: Pending },
    /// A login under way, and no answer: the account service did not come back. It
    /// shows a client id it does not know on its own page, so that id goes.
    NotBack { pending: Pending },
    /// A login under way in this tab, no answer, and it is marked taken or given up in
    /// [`UNDER_WAY`]: the tab's `sessionStorage` is a stale one.
    Stale,
}

/// Takes the login under way out of `session` (once: it is removed whether it can be
/// read or not) and puts it with the answer the shell handed over, if any: the login
/// whose copy in `local` has the answer's state, else this tab's if it has no copy (one
/// written by an older version, or refused). Both are marked taken; entries older than
/// half an hour at `now` (ms since 1970) go.
pub(crate) fn take_return(
    session: &dyn Kv,
    local: &dyn Kv,
    answer: Option<Zeroizing<String>>,
    now: f64,
) -> Return {
    let pending = session
        .get(PENDING)
        .map(Zeroizing::new)
        .and_then(|text| serde_json::from_str::<Pending>(&text).ok());
    session.remove(PENDING);
    let mut copies = Copies::read(local);
    copies.prune(now);
    let returned = match answer {
        Some(search) => {
            let state = {
                let parameters = parameters(&search);
                let states: Vec<&str> = values(&parameters, "state").collect();
                match states.as_slice() {
                    [state] => Some(Zeroizing::new((*state).to_owned())),
                    _ => None,
                }
            };
            let entry = state.as_ref().and_then(|state| copies.take(state));
            if let Some(state) = state.as_ref().filter(|_| entry.is_some()) {
                copies.mark(state, now);
            }
            // This tab's is taken too: it is answered, or a stale one.
            if let Some(pending) = pending.as_ref() {
                copies.mark(&pending.state, now);
            }
            let ours = |pending: &Pending| {
                state
                    .as_ref()
                    .is_some_and(|state| state.as_str() == pending.state)
            };
            match (entry, pending) {
                (
                    Some(Kept {
                        pending: Some(kept),
                        ..
                    }),
                    _,
                ) => Return::Answered {
                    pending: kept,
                    search,
                },
                (Some(Kept { pending: None, .. }), _) => Return::Orphan,
                (None, Some(pending)) if !pending.copied => Return::Answered { pending, search },
                (None, Some(pending)) if ours(&pending) => Return::TooLate { pending },
                (None, _) => Return::Orphan,
            }
        }
        None => match pending {
            None => Return::Nothing,
            Some(pending) => {
                let entry = copies.take(&pending.state);
                copies.mark(&pending.state, now);
                match entry {
                    Some(Kept { pending: None, .. }) => Return::Stale,
                    // Its copy, or none: an older version's, a refused one, or one gone
                    // too old, dropped or damaged.
                    Some(_) | None => Return::NotBack { pending },
                }
            }
        },
    };
    let _ = copies.write(local);
    returned
}

#[cfg(test)]
mod tests {
    use super::super::kv::MemoryKv;
    use super::*;

    fn pending() -> Pending {
        Pending {
            homeserver: "https://matrix.example.org/".to_owned(),
            issuer: "https://account.example.org/".to_owned(),
            client_id: "01CLIENT".to_owned(),
            token_endpoint: "https://account.example.org/oauth2/token".to_owned(),
            revocation_endpoint: "https://account.example.org/oauth2/revoke".to_owned(),
            redirect_uri: "https://app.example.org/matrix-rat/".to_owned(),
            state: "S7aTe".to_owned(),
            verifier: "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_owned(),
            device_id: "DEVICEA".to_owned(),
            iss_required: false,
            typed_homeserver: Some("typed.example.net".to_owned()),
            reauth: false,
            reauth_user: None,
            again: false,
            copied: false,
        }
    }

    /// What a request fails with that the server answered with `status`.
    fn answered(status: u16) -> HttpError {
        use matrix_sdk::ruma::api::error::{ErrorBody, FromHttpResponseError};
        let status = matrix_sdk::reqwest::StatusCode::from_u16(status).unwrap();
        let answer = ErrorBody::Json(serde_json::json!({})).into_error(status);
        FromHttpResponseError::Server(answer).into()
    }

    #[test]
    fn a_login_is_refused_or_not_offered_only_where_the_server_says_so() {
        let busy = "Could not log in: the server has a problem; try again later.";
        let slower = "Could not log in: the server asks to slow down; try again in a moment.";
        let late = "Could not log in: it took too long.";
        for (status, login, service, page) in [
            (503, busy, busy, busy),
            (429, slower, slower, slower),
            (408, late, late, late),
            (
                400,
                "The login was refused: the server refused.",
                NOT_OFFERED,
                PAGE_REFUSED,
            ),
            (
                403,
                "The server refused this user name and password.",
                NOT_OFFERED,
                PAGE_REFUSED,
            ),
            (
                404,
                "The login was refused: the server refused.",
                NOT_OFFERED,
                PAGE_REFUSED,
            ),
        ] {
            assert_eq!(not_logged_in(&answered(status).into()), login, "{status}");
            assert_eq!(no_account_service(&answered(status)), service, "{status}");
            let asked = OAuthError::Discovery(answered(status).into());
            assert_eq!(not_registered(&asked), page, "{status}");
        }
    }

    const PAGE_REFUSED: &str = "The account service refused to register this page.";

    /// The SDK keeps no status of these answers: what the account service said tells.
    #[test]
    fn a_page_is_refused_only_where_the_account_service_says_so() {
        use matrix_sdk::authentication::oauth::error::{
            OAuthClientRegistrationError as NoClient, RequestTokenError,
        };
        let busy = "Could not log in: the server has a problem; try again later.";
        let error = "Could not log in: the server answered with an error.";
        for (code, expected) in [
            ("invalid_client_metadata", PAGE_REFUSED),
            ("invalid_redirect_uri", PAGE_REFUSED),
            ("server_error", busy),
            ("temporarily_unavailable", busy),
            ("Too many requests", error),
        ] {
            let said = serde_json::from_value(serde_json::json!({ "error": code })).unwrap();
            let said = NoClient::OAuth(RequestTokenError::ServerResponse(said));
            let said = not_registered(&OAuthError::ClientRegistration(said));
            assert_eq!(said, expected, "{code}");
        }
        let unreadable = NoClient::OAuth(RequestTokenError::Other("<html>".to_owned()));
        assert_eq!(
            not_registered(&OAuthError::ClientRegistration(unreadable)),
            "Could not log in: the server's answer could not be read."
        );
    }

    #[tokio::test]
    async fn without_a_network_a_login_says_that_nobody_was_reached() {
        use crate::matrix::reason::tests::unreachable;
        use matrix_sdk::authentication::oauth::error::OAuthClientRegistrationError as NoClient;
        let nobody = "Could not log in: the server could not be reached.";
        assert_eq!(no_account_service(&unreachable().await), nobody);
        assert_eq!(
            not_logged_in(&unreachable().await.into()),
            "Could not reach the homeserver."
        );
        let asked = OAuthError::Discovery(unreachable().await.into());
        assert_eq!(not_registered(&asked), nobody);
        assert_eq!(
            not_registered(&OAuthError::ClientRegistration(NoClient::NotSupported)),
            "The account service refused to register this page."
        );
    }

    #[tokio::test]
    async fn a_new_login_is_refused_by_the_homeserver_only_where_it_says_so() {
        use crate::matrix::reason::tests::{broken_off, unanswered, unreachable};
        let refused = "The homeserver refused the new login; try again here.";
        let busy = "Could not log in: the server has a problem; try again later.";
        let slower = "Could not log in: the server asks to slow down; try again in a moment.";
        for (status, expected) in [
            (400, refused),
            (401, refused),
            (403, refused),
            (404, refused),
            (408, "Could not log in: it took too long."),
            (429, slower),
            (500, busy),
            (502, busy),
            (503, busy),
        ] {
            let answer = matrix_sdk::ruma::exports::http::Response::builder().status(status);
            let answer = matrix_sdk::reqwest::Response::from(answer.body("").unwrap());
            let err = answer.error_for_status().unwrap_err();
            assert_eq!(not_confirmed(&err), expected, "{status}");
        }
        for (err, expected) in [
            (unreachable().await, "the server could not be reached"),
            (unanswered().await, "the server did not answer in time"),
            (broken_off().await, "the server's answer could not be read"),
        ] {
            let HttpError::Reqwest(err) = err else {
                panic!("none of a request");
            };
            let expected = format!("Could not log in: {expected}.");
            assert_eq!(not_confirmed(&err), expected);
        }
    }

    /// A server that is slow may be there, and has refused nothing either.
    #[tokio::test]
    async fn a_login_without_an_answer_in_time_or_with_a_broken_one_says_so() {
        use crate::matrix::reason::tests::{broken_off, unanswered};
        let slow = "Could not log in: the server did not answer in time.";
        let broken = "Could not log in: the server's answer could not be read.";
        assert_eq!(not_logged_in(&unanswered().await.into()), slow);
        assert_eq!(not_logged_in(&broken_off().await.into()), broken);
        assert_eq!(no_account_service(&unanswered().await), slow);
        assert_eq!(no_account_service(&broken_off().await), broken);
        let asked = OAuthError::Discovery(unanswered().await.into());
        assert_eq!(not_registered(&asked), slow);
        let asked = OAuthError::Discovery(broken_off().await.into());
        assert_eq!(not_registered(&asked), broken);
    }

    /// A page start's clock (ms since 1970).
    const NOW: f64 = 1_764_000_000_000.0;

    #[test]
    fn pkce_s256_is_rfc_7636_appendix_b() {
        // The appendix's 32 random octets, its verifier and its challenge.
        let octets = [
            116, 24, 223, 180, 151, 153, 224, 37, 79, 250, 96, 125, 216, 173, 187, 186, 22, 212,
            37, 77, 105, 214, 191, 240, 91, 88, 5, 88, 83, 132, 141, 121,
        ];
        let verifier = verifier(&octets);
        assert_eq!(verifier, "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(
            challenge(&verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        // A state: base64url without padding.
        let state = state(&[0xff; STATE_RANDOM]);
        assert_eq!(state.len(), 22);
        assert!(!state.contains(&['+', '/', '='][..]));
    }

    #[test]
    fn the_browser_login_is_offered_by_the_pages_origin() {
        assert_eq!(
            registration_kind("https:", "tylerstyle.github.io"),
            Some(Registration::Web)
        );
        assert_eq!(
            registration_kind("https:", "localhost"),
            Some(Registration::Web)
        );
        for host in ["localhost", "127.0.0.1", "[::1]"] {
            assert_eq!(
                registration_kind("http:", host),
                Some(Registration::Native),
                "{host}"
            );
        }
        for host in [
            "192.168.1.20",
            "home.lan",
            "127.0.0.2",
            "localhost.example.org",
        ] {
            assert_eq!(registration_kind("http:", host), None, "{host}");
        }
        assert_eq!(registration_kind("file:", ""), None);
    }

    #[test]
    fn https_is_required_where_secrets_go() {
        let url = |text: &str| Url::parse(text).unwrap();
        assert!(require_https(&url("https://account.example.org/token")));
        assert!(!require_https(&url("http://account.example.org/token")));
        assert!(!require_https(&url("http://localhost:8080/token")));
        assert!(https_or_loopback(&url("https://matrix.example.org/")));
        assert!(https_or_loopback(&url("http://127.0.0.1:8080/")));
        assert!(https_or_loopback(&url("http://[::1]:8080/")));
        assert!(https_or_loopback(&url("http://localhost/")));
        assert!(!https_or_loopback(&url("http://matrix.example.org/")));
        assert!(!https_or_loopback(&url("http://192.168.1.20:8008/")));
    }

    #[test]
    fn the_authorization_address_carries_the_login() {
        let endpoint = Url::parse("https://account.example.org/authorize?x=1").unwrap();
        let mut login = pending();
        let url = authorization_url(&endpoint, &login, None);
        assert_eq!(url.host_str(), Some("account.example.org"));
        let parameters = parameters(url.query().unwrap());
        let get = |name| values(&parameters, name).collect::<Vec<_>>();
        assert_eq!(get("x"), ["1"]);
        assert_eq!(get("response_type"), ["code"]);
        assert_eq!(get("response_mode"), ["query"]);
        assert_eq!(get("client_id"), ["01CLIENT"]);
        assert_eq!(get("redirect_uri"), ["https://app.example.org/matrix-rat/"]);
        assert_eq!(
            get("scope"),
            ["urn:matrix:client:api:* urn:matrix:client:device:DEVICEA"]
        );
        assert_eq!(get("state"), ["S7aTe"]);
        assert_eq!(
            get("code_challenge"),
            ["E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"]
        );
        assert_eq!(get("code_challenge_method"), ["S256"]);
        assert!(get("login_hint").is_empty());
        // The verifier itself never leaves the tab, nor does the homeserver as typed,
        // nor does `reauth_user` unless passed explicitly as `login_hint`.
        assert!(!url.as_str().contains(&login.verifier));
        assert!(!url.as_str().contains("typed.example.net"));
        login.reauth_user = Some("@secret-target:example.org".to_owned());
        let url_without_hint = authorization_url(&endpoint, &login, None);
        assert!(!url_without_hint.as_str().contains("secret-target"));

        login.reauth = true;
        login.reauth_user = Some("@alice:example.org".to_owned());
        let url = authorization_url(&endpoint, &login, Some("@alice:example.org"));
        let again = super::parameters(url.query().unwrap());
        assert_eq!(
            values(&again, "login_hint").collect::<Vec<_>>(),
            ["mxid:@alice:example.org"]
        );
    }

    #[test]
    fn an_answer_is_a_state_with_a_code_or_an_error() {
        assert!(is_answer("?code=abc&state=xyz"));
        assert!(is_answer("state=xyz&code=abc"));
        assert!(is_answer("?error=access_denied&state=xyz"));
        assert!(!is_answer("?code=abc"));
        assert!(!is_answer("?state=xyz"));
        assert!(!is_answer("?demo"));
        assert!(!is_answer(""));
        assert!(!is_answer("?codes=1&states=2"));
    }

    #[test]
    fn the_answer_is_read_after_its_state_is_checked() {
        let login = pending();
        let Ok(Answer::Code(code)) = read_answer("?code=c0de%2Bx&state=S7aTe", &login) else {
            panic!("a code");
        };
        assert_eq!(code.as_str(), "c0de+x");
        // Another login's state, none, or two.
        for search in [
            "?code=c0de&state=other",
            "?code=c0de",
            "?code=c0de&state=S7aTe&state=S7aTe",
            "?code=c0de&state=s7ate",
        ] {
            assert_eq!(
                read_answer(search, &login).err(),
                Some(Unusable::OtherLogin),
                "{search}"
            );
        }
        // An error is named only for this login's state.
        assert_eq!(
            read_answer("?error=access_denied&state=other", &login).err(),
            Some(Unusable::OtherLogin)
        );
        let Ok(Answer::Refused(code)) = read_answer(
            "?error=access_denied&error_description=The+user+said+no&state=S7aTe",
            &login,
        ) else {
            panic!("a refusal");
        };
        assert_eq!(code, "access_denied");
        assert_eq!(
            refused_note(code),
            "The login was not completed (access_denied); try again here."
        );
        // What the server put in its error code is not shown: RFC 6749's codes only.
        for (raw, shown) in [
            ("%3Cb%3Ebad%3C%2Fb%3E%20%40alice", "other"),
            ("temporarily_unavailable", "temporarily_unavailable"),
            ("server_error", "server_error"),
            ("access_denied_x", "other"),
            ("", "other"),
        ] {
            let search = format!("?error={raw}&state=S7aTe");
            let Ok(Answer::Refused(code)) = read_answer(&search, &login) else {
                panic!("a refusal");
            };
            assert_eq!(code, shown, "{raw}");
        }
        let long = format!("?error={}&state=S7aTe", "x".repeat(100));
        let Ok(Answer::Refused(code)) = read_answer(&long, &login) else {
            panic!("a refusal");
        };
        assert_eq!(code, "other");
        assert_eq!(
            refused_note(code),
            "Could not log in: the server answered with an error."
        );
        // No code, an empty one or two.
        for search in [
            "?state=S7aTe",
            "?code=&state=S7aTe",
            "?code=a&code=b&state=S7aTe",
        ] {
            assert_eq!(
                read_answer(search, &login).err(),
                Some(Unusable::NoCode),
                "{search}"
            );
        }
    }

    /// RFC 9207: an answer that names an account service must name the one the login
    /// went to; one that names none is used only where the account service did not say
    /// it names itself.
    #[test]
    fn the_answer_names_the_account_service_the_login_went_to() {
        let mut login = pending();
        let iss = |value: &str| {
            format!(
                "?code=c0de&state=S7aTe&iss={}",
                url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
            )
        };
        // The same account service, also as written without the closing slash.
        for value in [
            "https://account.example.org/",
            "https://account.example.org",
        ] {
            assert!(
                matches!(read_answer(&iss(value), &login), Ok(Answer::Code(_))),
                "{value}"
            );
        }
        // Another one (an attacker's that sent the browser on), or a look-alike.
        for value in [
            "https://account.attacker.example/",
            "https://account.example.org.attacker.example/",
            "https://account.example.org/other/",
            "http://account.example.org/",
            "account.example.org",
            "",
        ] {
            assert_eq!(
                read_answer(&iss(value), &login).err(),
                Some(Unusable::OtherService),
                "{value}"
            );
        }
        // Two of them, and an error answer naming another.
        let two = "?code=c0de&state=S7aTe&iss=https%3A%2F%2Faccount.example.org%2F&iss=https%3A%2F%2Fa.example%2F";
        assert_eq!(read_answer(two, &login).err(), Some(Unusable::OtherService));
        let error = "?error=access_denied&state=S7aTe&iss=https%3A%2F%2Fa.example%2F";
        assert_eq!(
            read_answer(error, &login).err(),
            Some(Unusable::OtherService)
        );
        // The state still comes first.
        assert_eq!(
            read_answer(
                "?code=c0de&state=other&iss=https%3A%2F%2Fa.example%2F",
                &login
            )
            .err(),
            Some(Unusable::OtherLogin)
        );
        // None at all: used, unless the account service said it names itself.
        assert!(matches!(
            read_answer("?code=c0de&state=S7aTe", &login),
            Ok(Answer::Code(_))
        ));
        login.iss_required = true;
        assert_eq!(
            read_answer("?code=c0de&state=S7aTe", &login).err(),
            Some(Unusable::OtherService)
        );
        assert!(matches!(
            read_answer(&iss("https://account.example.org/"), &login),
            Ok(Answer::Code(_))
        ));
        // The mark goes over the redirect, and a login under way written before it
        // existed requires nothing.
        let session = MemoryKv::default();
        login.write(&session).unwrap();
        let Return::NotBack { pending: read } =
            take_return(&session, &MemoryKv::default(), None, NOW)
        else {
            panic!("the login under way was not read back");
        };
        assert!(read.iss_required);
        assert_eq!(read.typed_homeserver.as_deref(), Some("typed.example.net"));
        assert_eq!(read.revocation_endpoint, login.revocation_endpoint);
    }

    #[test]
    fn the_token_request_and_its_answers() {
        let body = token_request(&pending(), "c0de+x");
        let parameters = parameters(&body);
        let get = |name| values(&parameters, name).collect::<Vec<_>>();
        assert_eq!(get("grant_type"), ["authorization_code"]);
        assert_eq!(get("code"), ["c0de+x"]);
        assert_eq!(get("redirect_uri"), ["https://app.example.org/matrix-rat/"]);
        assert_eq!(get("client_id"), ["01CLIENT"]);
        assert_eq!(
            get("code_verifier"),
            ["dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"]
        );

        let granted = read_granted(
            r#"{"access_token":"at","refresh_token":"rt","token_type":"Bearer","expires_in":300}"#,
        )
        .unwrap();
        assert_eq!(granted.access_token, "at");
        assert_eq!(granted.refresh_token.as_deref(), Some("rt"));
        let granted = read_granted(r#"{"access_token":"at","refresh_token":""}"#).unwrap();
        assert_eq!(granted.refresh_token, None);
        assert!(read_granted(r#"{"access_token":"at","token_type":"mac"}"#).is_none());
        assert!(read_granted(r#"{"access_token":""}"#).is_none());
        assert!(read_granted(r#"{"refresh_token":"rt"}"#).is_none());
        assert!(read_granted("<html>").is_none());
    }

    /// Only a no is called one. Else the reason is said, and that it can be tried again.
    #[test]
    fn a_token_request_is_refused_only_where_the_account_service_says_so() {
        let said = |status, body: &str| {
            let why = NoTokens::read(status, body);
            let words = match why {
                NoTokens::InvalidClient => "a new registration".to_owned(),
                NoTokens::Refused(code) => refused_note(code),
                NoTokens::Because(why) => because(why),
            };
            (words, why.in_the_console())
        };
        let (refused, nothing) = (
            "the token request was refused",
            "nothing came of the token request",
        );
        let no = "Could not log in: the server refused.";
        let busy = "Could not log in: the server has a problem; try again later.";
        for (status, expected, log) in [
            (400, no, refused),
            (
                403,
                "Could not log in: the server does not allow it.",
                refused,
            ),
            (404, no, refused),
            (408, "Could not log in: it took too long.", nothing),
            (
                429,
                "Could not log in: the server asks to slow down; try again in a moment.",
                nothing,
            ),
            (500, busy, nothing),
            (502, busy, nothing),
            (503, busy, nothing),
        ] {
            for body in [
                "Bad Gateway",
                "",
                r#"{"error":"<script>"}"#,
                r#"{"error":1}"#,
            ] {
                assert_eq!(
                    said(status, body),
                    (expected.to_owned(), log),
                    "{status} {body}"
                );
            }
        }
        // Its own word counts before the status.
        let used = r#"{"error":"invalid_grant","error_description":"used"}"#;
        let words = "The login was not completed (invalid_grant); try again here.";
        assert_eq!(said(400, used), (words.to_owned(), refused));
        for code in ["server_error", "temporarily_unavailable"] {
            let body = format!(r#"{{"error":"{code}"}}"#);
            assert_eq!(said(400, &body), (busy.to_owned(), nothing), "{code}");
        }
        assert_eq!(said(401, r#"{"error":"invalid_client"}"#).1, refused);
    }

    #[tokio::test]
    async fn a_token_request_without_an_answer_says_why() {
        use crate::matrix::reason::tests::{broken_off, unanswered, unreachable};
        for (err, expected) in [
            (unreachable().await, NOT_REACHED),
            (broken_off().await, NOT_READ),
            (
                unanswered().await,
                "Could not log in: the server did not answer in time.",
            ),
        ] {
            let HttpError::Reqwest(err) = err else {
                panic!("none of a request");
            };
            assert_eq!(not_answered(&err), expected);
        }
    }

    #[test]
    fn tokens_that_are_not_kept_are_revoked_for_the_client() {
        let body = revocation_request("at+1", "access_token", "01CLIENT");
        let parameters = parameters(&body);
        let get = |name| values(&parameters, name).collect::<Vec<_>>();
        assert_eq!(get("token"), ["at+1"]);
        assert_eq!(get("token_type_hint"), ["access_token"]);
        assert_eq!(get("client_id"), ["01CLIENT"]);
    }

    #[test]
    fn a_login_that_is_not_kept_ends_with_one_token() {
        assert_eq!(ends_login("at", Some("rt")), ("rt", "refresh_token"));
        assert_eq!(ends_login("at", None), ("at", "access_token"));
    }

    #[test]
    fn the_notes_say_what_to_do_and_name_nothing_of_the_login() {
        // The orphan answer's note, as the design words it.
        assert_eq!(ORPHAN, "No OAuth login was started here; try again here.");
        for note in [
            ORPHAN,
            OTHER_LOGIN,
            TOO_LATE,
            OTHER_SERVICE,
            INVALID_CLIENT,
            REGISTERING_AGAIN,
        ] {
            assert!(note.contains("again"), "{note}");
            for detail in ["code=", "state", "client_id", "http", "@", "{"] {
                assert!(!note.contains(detail), "{note}");
            }
        }
    }

    /// The stores are made for the device `whoami` names, which a server may choose
    /// over the one the login asked for; an answer that names none is not used.
    #[test]
    fn whoami_names_the_account_and_the_device_the_stores_are_made_for() {
        let (user, device) = read_whoami(
            r#"{"user_id":"@alice:example.org","device_id":"DEVICEA","is_guest":false}"#,
        )
        .unwrap();
        assert_eq!(user.as_str(), "@alice:example.org");
        assert_eq!(device, "DEVICEA");
        let (_, device) =
            read_whoami(r#"{"user_id":"@alice:example.org","device_id":"OTHER"}"#).unwrap();
        assert_eq!(device, "OTHER");
        for body in [
            r#"{"user_id":"@alice:example.org"}"#,
            r#"{"user_id":"@alice:example.org","device_id":null}"#,
            r#"{"user_id":"@alice:example.org","device_id":""}"#,
            r#"{"user_id":"@alice:example.org","device_id":" "}"#,
        ] {
            assert_eq!(read_whoami(body).err(), Some(NotWhoAmI::NoDevice), "{body}");
        }
        for body in [
            r#"{"user_id":"alice","device_id":"DEVICEA"}"#,
            r#"{"device_id":"DEVICEA"}"#,
            "[]",
            "",
        ] {
            assert_eq!(
                read_whoami(body).err(),
                Some(NotWhoAmI::Unreadable),
                "{body}"
            );
        }
    }

    #[test]
    fn invalid_client_drops_the_client_id_once() {
        let local = MemoryKv::default();
        let login = pending();
        remember_client(&local, &login.registered(), &login.client_id).unwrap();
        let local_page = Registered {
            redirect_uri: "http://127.0.0.1:8080/",
            ..login.registered()
        };
        remember_client(&local, &local_page, "LOCAL").unwrap();
        assert_eq!(
            NoTokens::read(401, r#"{"error":"invalid_client"}"#),
            NoTokens::InvalidClient
        );
        forget_client(&local, &login.registered(), &login.client_id);
        // The next login registers anew; the other page's client stays.
        assert_eq!(cached_client(&local, &login.registered()), None);
        assert_eq!(cached_client(&local, &local_page).as_deref(), Some("LOCAL"));
        // A newer registration is not dropped for an older id's refusal.
        remember_client(&local, &login.registered(), "NEWER").unwrap();
        forget_client(&local, &login.registered(), &login.client_id);
        assert_eq!(
            cached_client(&local, &login.registered()).as_deref(),
            Some("NEWER")
        );

        // The login starts again by itself once; the login started again does not.
        assert_eq!(after_invalid_client(&login), AfterInvalidClient::StartAgain);
        let mut again = pending();
        again.again = true;
        assert_eq!(after_invalid_client(&again), AfterInvalidClient::GiveUp);
        // The mark goes over the redirect with the login (and a login written before
        // it existed reads as a first one).
        let session = MemoryKv::default();
        again.write(&session).unwrap();
        let Return::NotBack { pending: read } =
            take_return(&session, &MemoryKv::default(), None, NOW)
        else {
            panic!("the login under way was not read back");
        };
        assert!(read.again);
        let old = r#"{"homeserver":"h","issuer":"i","client_id":"c","token_endpoint":"t",
            "redirect_uri":"r","state":"s","verifier":"v","device_id":"d"}"#;
        session.set(PENDING, old).unwrap();
        let Return::NotBack { pending: read } =
            take_return(&session, &MemoryKv::default(), None, NOW)
        else {
            panic!("the older login under way was not read");
        };
        assert!(!read.again && !read.reauth && !read.iss_required);
        assert!(
            read.revocation_endpoint.is_empty()
                && read.typed_homeserver.is_none()
                && read.reauth_user.is_none()
        );
        assert_eq!(after_invalid_client(&read), AfterInvalidClient::StartAgain);
    }

    #[test]
    fn the_client_cache_is_keyed_by_account_service_homeserver_and_redirect_address() {
        let local = MemoryKv::default();
        let at = |issuer, homeserver, redirect_uri| Registered {
            issuer,
            homeserver,
            redirect_uri,
        };
        let issuer = "https://account.example.org/";
        let server = "https://matrix.example.org/";
        let released = "https://tylerstyle.github.io/matrix-rat/";
        let preview = "https://tylerstyle.github.io/matrix-rat/preview/";
        assert_eq!(cached_client(&local, &at(issuer, server, released)), None);
        remember_client(&local, &at(issuer, server, released), "RELEASED").unwrap();
        remember_client(&local, &at(issuer, server, preview), "PREVIEW").unwrap();
        remember_client(
            &local,
            &at("https://other.example.org/", server, released),
            "OTHER",
        )
        .unwrap();
        assert_eq!(
            cached_client(&local, &at(issuer, server, released)).as_deref(),
            Some("RELEASED")
        );
        assert_eq!(
            cached_client(&local, &at(issuer, server, preview)).as_deref(),
            Some("PREVIEW")
        );
        assert_eq!(
            cached_client(&local, &at("https://other.example.org/", server, released)).as_deref(),
            Some("OTHER")
        );
        // A homeserver that names this account service (registering at an endpoint of
        // its own) plants nothing under the real homeserver's entry, nor finds it.
        let rogue = "https://rogue.example.net/";
        assert_eq!(cached_client(&local, &at(issuer, rogue, released)), None);
        remember_client(&local, &at(issuer, rogue, released), "PLANTED").unwrap();
        assert_eq!(
            cached_client(&local, &at(issuer, server, released)).as_deref(),
            Some("RELEASED")
        );
        // A cache that cannot be read is empty, and is written anew.
        local.set(CLIENTS, "not json").unwrap();
        assert_eq!(cached_client(&local, &at(issuer, server, released)), None);
        remember_client(&local, &at(issuer, server, released), "AGAIN").unwrap();
        assert_eq!(
            cached_client(&local, &at(issuer, server, released)).as_deref(),
            Some("AGAIN")
        );
        // The last one dropped removes the cache.
        forget_client(&local, &at(issuer, server, released), "AGAIN");
        assert_eq!(local.get(CLIENTS), None);
        // Entries of the older key (no homeserver) are not used, and go at a write.
        local
            .set(CLIENTS, &format!(r#"{{"{issuer} {released}":"OLD"}}"#))
            .unwrap();
        assert_eq!(cached_client(&local, &at(issuer, server, released)), None);
        remember_client(&local, &at(issuer, server, preview), "NEW").unwrap();
        assert!(!local.get(CLIENTS).unwrap().contains("OLD"));
    }

    #[test]
    fn a_page_start_takes_the_login_under_way_once() {
        let session = MemoryKv::default();
        let answer = || Some(Zeroizing::new("?code=c&state=S7aTe".to_owned()));

        // Nothing under way, nothing came.
        assert!(matches!(
            take_return(&session, &MemoryKv::default(), None, NOW),
            Return::Nothing
        ));

        // The answer to the login under way.
        pending().write(&session).unwrap();
        let Return::Answered {
            pending: got,
            search,
        } = take_return(&session, &MemoryKv::default(), answer(), NOW)
        else {
            panic!("answered");
        };
        assert_eq!(got.state, "S7aTe");
        assert_eq!(search.as_str(), "?code=c&state=S7aTe");
        // Single use: the same answer again is an orphan.
        assert_eq!(session.get(PENDING), None);
        assert!(matches!(
            take_return(&session, &MemoryKv::default(), answer(), NOW),
            Return::Orphan
        ));

        // A login under way that never came back: its client id goes from the cache.
        let local = MemoryKv::default();
        let login = pending();
        remember_client(&local, &login.registered(), &login.client_id).unwrap();
        login.write(&session).unwrap();
        let Return::NotBack { pending: lost } =
            take_return(&session, &MemoryKv::default(), None, NOW)
        else {
            panic!("not back");
        };
        forget_client(&local, &lost.registered(), &lost.client_id);
        assert_eq!(cached_client(&local, &login.registered()), None);
        assert_eq!(session.get(PENDING), None);

        // One that cannot be read is removed all the same.
        session.set(PENDING, "{").unwrap();
        assert!(matches!(
            take_return(&session, &MemoryKv::default(), answer(), NOW),
            Return::Orphan
        ));
        assert_eq!(session.get(PENDING), None);
    }

    /// Esc on a login under way gives up only that login: not one another page of the
    /// tab started since, and never the client id.
    #[test]
    fn giving_up_takes_only_this_login_and_keeps_its_client_id() {
        let session = MemoryKv::default();
        let local = MemoryKv::default();
        let login = pending();
        remember_client(&local, &login.registered(), &login.client_id).unwrap();
        // Nothing under way: nothing to take.
        assert!(!give_up(&session, &local, &login.state, NOW));
        login.write(&session).unwrap();
        // Another login's state: it stays.
        assert!(!give_up(&session, &local, "0ther", NOW));
        assert!(session.get(PENDING).is_some());
        // This login's: it goes; the client id stays.
        assert!(give_up(&session, &local, &login.state, NOW));
        assert_eq!(session.get(PENDING), None);
        assert_eq!(
            cached_client(&local, &login.registered()).as_deref(),
            Some("01CLIENT")
        );
        // One that cannot be read is not this login's.
        session.set(PENDING, "{").unwrap();
        assert!(!give_up(&session, &local, &login.state, NOW));
        assert!(session.get(PENDING).is_some());
    }

    fn answer(search: &str) -> Option<Zeroizing<String>> {
        Some(Zeroizing::new(search.to_owned()))
    }

    fn login(state: &str, local: &dyn Kv, at: f64) -> Pending {
        let mut login = pending();
        login.state = state.to_owned();
        login.copied = keep_copy(local, &login, at);
        login
    }

    /// The entry of `state` in `local`: Some(true) a copy, Some(false) a mark.
    fn entry(local: &dyn Kv, state: &str) -> Option<bool> {
        Copies::read(local)
            .0
            .get(state)
            .map(|kept| kept.pending.is_some())
    }

    /// Chrome's back/forward cache may give the page that comes back a stale
    /// `sessionStorage`: an earlier login under way. The answer finds its own login by its
    /// state among the copies, and a stale login under way with no answer is left
    /// without a word (check/smoke.mjs part "oauth": a Cancel after a logout).
    #[test]
    fn the_answer_finds_its_login_whatever_a_stale_tab_holds() {
        let session = MemoryKv::default();
        let local = MemoryKv::default();
        let first = login("F1rst", &local, NOW);
        assert!(first.copied);
        first.write(&session).unwrap();
        let Return::Answered { pending: got, .. } =
            take_return(&session, &local, answer("?code=c&state=F1rst"), NOW)
        else {
            panic!("the first login was not answered");
        };
        assert_eq!(got.state, "F1rst");
        // Taken: a mark stays, without the verifier.
        assert_eq!(entry(&local, "F1rst"), Some(false));
        assert!(!local.get(UNDER_WAY).unwrap().contains(&first.verifier));

        // A second login; the tab comes back holding the first again.
        let second = login("S3cond", &local, NOW + 1000.0);
        first.write(&session).unwrap();
        let Return::Answered {
            pending: got,
            search,
        } = take_return(
            &session,
            &local,
            answer("?error=access_denied&state=S3cond"),
            NOW + 2000.0,
        )
        else {
            panic!("the second login was not answered");
        };
        assert_eq!(got.state, second.state);
        assert!(matches!(
            read_answer(&search, &got),
            Ok(Answer::Refused("access_denied"))
        ));
        assert_eq!(session.get(PENDING), None);
        assert_eq!(entry(&local, "S3cond"), Some(false));

        // The stale tab once more, and no answer (a reload): nothing to tell.
        first.write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, None, NOW + 3000.0),
            Return::Stale
        ));
        assert_eq!(session.get(PENDING), None);
    }

    /// An answer never finishes a login taken or given up, whatever the tab holds; and
    /// any answer takes the tab's login under way.
    #[test]
    fn an_answer_finishes_no_login_taken_or_given_up() {
        let session = MemoryKv::default();
        let local = MemoryKv::default();
        // Taken: the same answer again, with a stale tab holding it, finishes nothing.
        let taken = login("T4ken", &local, NOW);
        taken.write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, answer("?code=c&state=T4ken"), NOW),
            Return::Answered { .. }
        ));
        taken.write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, answer("?code=c&state=T4ken"), NOW),
            Return::Orphan
        ));
        // Given up with Esc, then a stale tab holding it, and its answer.
        let given_up = login("G1ven", &local, NOW);
        given_up.write(&session).unwrap();
        assert!(give_up(&session, &local, "G1ven", NOW));
        given_up.write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, answer("?code=c&state=G1ven"), NOW),
            Return::Orphan
        ));
        // Left by a logout.
        let forgotten = login("F0rgot", &local, NOW);
        forgotten.write(&session).unwrap();
        forget_under_way(&session, &local, NOW);
        forgotten.write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, answer("?code=c&state=F0rgot"), NOW),
            Return::Orphan
        ));

        // The answer to another login than the tab's: the tab's is taken all the same.
        let other = login("0ther", &local, NOW);
        login("T4b", &local, NOW).write(&session).unwrap();
        let Return::Answered { pending: got, .. } =
            take_return(&session, &local, answer("?code=c&state=0ther"), NOW)
        else {
            panic!("the other login was not answered");
        };
        assert_eq!(got.state, other.state);
        assert_eq!(entry(&local, "T4b"), Some(false));
        // An answer whose state has no entry is not read with a copied tab's login.
        login("T4b2", &local, NOW).write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, answer("?code=c&state=Made-up"), NOW),
            Return::Orphan
        ));
        assert_eq!(entry(&local, "Made-up"), None);
        assert_eq!(entry(&local, "T4b2"), Some(false));
        // Two states: no copy is looked up, and the tab's copied login is taken.
        login("Tw1ce", &local, NOW).write(&session).unwrap();
        assert!(matches!(
            take_return(
                &session,
                &local,
                answer("?code=c&state=Tw1ce&state=Tw1ce"),
                NOW
            ),
            Return::Orphan
        ));
        assert_eq!(entry(&local, "Tw1ce"), Some(false));
    }

    /// An older version's login under way (no copy), and one whose copy the browser
    /// refused, are read from the tab as before.
    #[test]
    fn a_login_without_a_copy_is_read_from_the_tab() {
        /// Reads what is there, refuses every write.
        struct Refusing(MemoryKv);
        impl Kv for Refusing {
            fn read(&self, name: &str) -> Result<Option<String>, super::super::kv::Unreadable> {
                self.0.read(name)
            }
            fn set(&self, _: &str, _: &str) -> Result<(), Refused> {
                Err(Refused)
            }
            fn remove(&self, name: &str) {
                self.0.remove(name);
            }
        }
        let session = MemoryKv::default();
        let readable = MemoryKv::default();
        login("Ear1ier", &readable, NOW);
        let local = Refusing(readable);
        let refused = login("S7aTe", &local, NOW);
        assert!(!refused.copied);
        assert_eq!(entry(&local, "S7aTe"), None);
        assert_eq!(entry(&local, "Ear1ier"), Some(true));
        refused.write(&session).unwrap();
        let Return::Answered {
            pending: got,
            search,
        } = take_return(&session, &local, answer("?code=c&state=S7aTe"), NOW)
        else {
            panic!("the refused copy's login was not answered");
        };
        assert_eq!(got.state, "S7aTe");
        assert!(matches!(read_answer(&search, &got), Ok(Answer::Code(_))));

        // An older version's: its answer, and another state's is read with it and refused.
        let local = MemoryKv::default();
        pending().write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, answer("?code=c&state=S7aTe"), NOW),
            Return::Answered { .. }
        ));
        pending().write(&session).unwrap();
        let Return::Answered {
            pending: got,
            search,
        } = take_return(&session, &local, answer("?code=c&state=0ther"), NOW)
        else {
            panic!("an answer with this tab's login under way");
        };
        assert!(matches!(
            read_answer(&search, &got),
            Err(Unusable::OtherLogin)
        ));
    }

    /// A login that did not come back is told once, from its copy, an older version's
    /// login under way (which has none) or a copy gone too old; a stale tab holding it
    /// again is not told.
    #[test]
    fn a_login_that_did_not_come_back_is_told_once() {
        let session = MemoryKv::default();
        let local = MemoryKv::default();
        let lost = login("S7aTe", &local, NOW);
        lost.write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, None, NOW),
            Return::NotBack { .. }
        ));
        lost.write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, None, NOW),
            Return::Stale
        ));
        let mut older = pending();
        older.state = "0lder".to_owned();
        older.write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, None, NOW),
            Return::NotBack { .. }
        ));
        older.write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, None, NOW),
            Return::Stale
        ));
        login("0ld", &local, NOW).write(&session).unwrap();
        assert!(matches!(
            take_return(&session, &local, None, NOW + COPY_MAX_AGE_MS),
            Return::NotBack { .. }
        ));
    }

    /// The answer to this tab's login after its copy went (half an hour): not used, and
    /// the login screen says so; in a tab that does not hold it, an orphan.
    #[test]
    fn an_answer_after_half_an_hour_is_too_late() {
        let session = MemoryKv::default();
        let local = MemoryKv::default();
        let late = NOW + COPY_MAX_AGE_MS + 1.0;
        login("S1ow", &local, NOW).write(&session).unwrap();
        let Return::TooLate { pending: got } =
            take_return(&session, &local, answer("?code=c&state=S1ow"), late)
        else {
            panic!("not too late");
        };
        assert_eq!(got.state, "S1ow");
        assert_eq!(entry(&local, "S1ow"), Some(false));
        login("S1ower", &local, NOW);
        assert!(matches!(
            take_return(&session, &local, answer("?code=c&state=S1ower"), late),
            Return::Orphan
        ));
    }

    /// Entries wait half an hour at most and eight at most, marks going first; damaged
    /// ones are none and go, the others stay.
    #[test]
    fn copies_go_after_half_an_hour_and_beyond_eight() {
        let session = MemoryKv::default();
        let local = MemoryKv::default();
        for i in 0..10_u8 {
            login(&format!("S{i}"), &local, NOW + f64::from(i));
        }
        let kept = Copies::read(&local);
        assert_eq!(kept.0.len(), COPIES_MAX);
        assert!(!kept.0.contains_key("S0") && !kept.0.contains_key("S1"));
        assert!(kept.0.contains_key("S2") && kept.0.contains_key("S9"));
        drop(kept);
        // A mark goes before a copy, however new.
        assert!(give_up(&session, &local, "S9", NOW + 20.0));
        login("S10", &local, NOW + 30.0);
        let kept = Copies::read(&local);
        assert!(!kept.0.contains_key("S9"));
        assert!(kept.0.contains_key("S2") && kept.0.contains_key("S10"));
        drop(kept);
        // Half an hour on, a page start drops them all: the answer finds none.
        assert!(matches!(
            take_return(
                &session,
                &local,
                answer("?code=c&state=S10"),
                NOW + COPY_MAX_AGE_MS + 40.0
            ),
            Return::Orphan
        ));
        assert_eq!(local.get(UNDER_WAY), None);
        // A clock set back half an hour drops them too.
        login("S7aTe", &local, NOW);
        assert!(matches!(
            take_return(&session, &local, None, NOW - COPY_MAX_AGE_MS - 10.0),
            Return::Nothing
        ));
        assert_eq!(local.get(UNDER_WAY), None);
        // Damaged: none, and gone at the next write.
        local.set(UNDER_WAY, "{").unwrap();
        assert!(Copies::read(&local).0.is_empty());
        assert!(matches!(
            take_return(&session, &local, None, NOW),
            Return::Nothing
        ));
        assert_eq!(local.get(UNDER_WAY), None);
        // An entry this version cannot read goes alone.
        login("G00d", &local, NOW);
        let text = local.get(UNDER_WAY).unwrap();
        local
            .set(UNDER_WAY, &text.replacen('{', r#"{"Bad":{"when":1},"#, 1))
            .unwrap();
        let kept = Copies::read(&local);
        assert!(kept.0.contains_key("G00d") && !kept.0.contains_key("Bad"));
    }

    /// Esc takes that login's copy and leaves a mark (and takes the tab's login under
    /// way only if it is that one); a logout marks every copy: no verifier stays.
    #[test]
    fn giving_up_and_logging_out_take_the_copies() {
        let session = MemoryKv::default();
        let local = MemoryKv::default();
        let given_up = login("G1ven", &local, NOW);
        given_up.write(&session).unwrap();
        let since = login("S1nce", &local, NOW);
        since.write(&session).unwrap();
        login("E1sewhere", &local, NOW);
        assert!(give_up(&session, &local, &given_up.state, NOW));
        assert!(session.get(PENDING).is_some());
        assert_eq!(entry(&local, "G1ven"), Some(false));
        assert_eq!(entry(&local, "S1nce"), Some(true));
        // Given up twice: nothing more goes.
        assert!(!give_up(&session, &local, &given_up.state, NOW));
        forget_under_way(&session, &local, NOW);
        assert_eq!(session.get(PENDING), None);
        assert_eq!(entry(&local, "S1nce"), Some(false));
        assert_eq!(entry(&local, "E1sewhere"), Some(false));
        assert!(!local.get(UNDER_WAY).unwrap().contains(&pending().verifier));
        // Nothing left: nothing to give up.
        assert!(!give_up(&session, &local, &since.state, NOW));
    }

    /// The copy the answer's state finds decides what the login is, a login again or a
    /// fresh one, whatever the stale tab holds.
    #[test]
    fn the_copy_decides_a_login_again_or_a_fresh_one() {
        let session = MemoryKv::default();
        let local = MemoryKv::default();
        let mut again = pending();
        again.state = "Aga1n".to_owned();
        again.reauth = true;
        again.reauth_user = Some("@alice:example.org".to_owned());
        again.typed_homeserver = None;
        again.copied = keep_copy(&local, &again, NOW);
        let fresh = login("Fr3sh", &local, NOW);
        again.write(&session).unwrap();
        let Return::Answered { pending: got, .. } =
            take_return(&session, &local, answer("?code=c&state=Fr3sh"), NOW)
        else {
            panic!("the fresh login was not answered");
        };
        assert!(!got.reauth && got.reauth_user.is_none());
        assert_eq!(got.typed_homeserver, fresh.typed_homeserver);

        again.state = "Aga1n2".to_owned();
        again.copied = keep_copy(&local, &again, NOW);
        fresh.write(&session).unwrap();
        let Return::Answered { pending: got, .. } =
            take_return(&session, &local, answer("?code=c&state=Aga1n2"), NOW)
        else {
            panic!("the login again was not answered");
        };
        assert!(got.reauth);
        assert_eq!(
            got.relogin_target("@other:example.org"),
            ("@alice:example.org", "DEVICEA")
        );
    }

    /// A copy holds the whole login under way, its verifier too, and when it was kept.
    #[test]
    fn a_copy_holds_the_login_under_way() {
        let local = MemoryKv::default();
        let kept = login("S7aTe", &local, NOW);
        let text = local.get(UNDER_WAY).unwrap();
        let read: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(read["S7aTe"]["at"].as_f64(), Some(NOW));
        assert_eq!(read["S7aTe"]["pending"]["state"].as_str(), Some("S7aTe"));
        assert_eq!(
            read["S7aTe"]["pending"]["verifier"].as_str(),
            Some(kept.verifier.as_str())
        );
    }
}
